// Package egress is the filtering egress proxy owned by the trusted supervisor. Only workspace hooks and
// language-tool installs reach it, through a Unix socket bind-mounted into their otherwise network-free
// sandbox. It accepts HTTP CONNECT and absolute-URI HTTP requests, resolves the destination name itself,
// admits only public unicast addresses, and connects to the vetted address it resolved, so a second
// resolution can never redirect it. It logs nothing.
package egress

import (
	"bufio"
	"bytes"
	"context"
	"errors"
	"fmt"
	"net"
	"net/http"
	"net/netip"
	"strconv"
	"strings"
	"sync"
	"time"
)

// Resolver resolves a host name to its addresses. Tests may map public-looking names to local servers.
type Resolver func(ctx context.Context, host string) ([]string, error)

// Dialer opens a TCP connection to an already vetted address.
type Dialer func(ctx context.Context, address string, port int) (net.Conn, error)

// Limits the proxy applies when Options leaves them zero.
const (
	// DefaultMaxConnections is the number of concurrent client connections; further ones are closed at once. A
	// package manager opens up to a few connections for each of its 64 parallel downloads and reads a closed one
	// as a network failure, so the bound stays above what one installation opens.
	DefaultMaxConnections = 256
	// DefaultIdleTimeout closes a client or upstream connection that moved no data for this long.
	DefaultIdleTimeout = 60 * time.Second
	// DefaultConnectTimeout bounds name resolution, upstream connection setup and receiving a request head.
	DefaultConnectTimeout = 10 * time.Second
)

const (
	// keepAliveTimeout closes a kept-alive client connection that sends no new request for this long.
	keepAliveTimeout = 5 * time.Second
	// maxHeaderBytes bounds a request line and its headers; a larger head is refused as a bad request.
	maxHeaderBytes = 16 * 1024
)

// Options configures a proxy.
type Options struct {
	// SocketPath is the Unix socket the proxy listens on.
	SocketPath string
	// Resolve resolves destination names; the system resolver by default.
	Resolve Resolver
	// Dial connects to vetted addresses; a plain TCP dial by default.
	Dial Dialer
	// MaxConnections limits concurrent client connections; DefaultMaxConnections when zero.
	MaxConnections int
	// IdleTimeout closes a connection without traffic; DefaultIdleTimeout when zero.
	IdleTimeout time.Duration
	// ConnectTimeout bounds resolution, connection setup and request heads; DefaultConnectTimeout when zero.
	ConnectTimeout time.Duration
}

// Proxy is a running egress proxy.
type Proxy struct {
	listener       net.Listener
	resolve        Resolver
	dial           Dialer
	maxConnections int
	idleTimeout    time.Duration
	connectTimeout time.Duration
	ctx            context.Context
	cancel         context.CancelFunc

	mu      sync.Mutex
	closed  bool
	clients int
	open    map[*idleConn]struct{}
	work    sync.WaitGroup
}

func defaultResolve(ctx context.Context, host string) ([]string, error) {
	return net.DefaultResolver.LookupHost(ctx, host)
}

func defaultDial(ctx context.Context, address string, port int) (net.Conn, error) {
	var dialer net.Dialer
	return dialer.DialContext(ctx, "tcp", net.JoinHostPort(address, strconv.Itoa(port)))
}

// Start listens on options.SocketPath and serves until Close.
func Start(ctx context.Context, options Options) (*Proxy, error) {
	var config net.ListenConfig
	listener, err := config.Listen(ctx, "unix", options.SocketPath)
	if err != nil {
		return nil, fmt.Errorf("egress proxy listen: %w", err)
	}
	p := &Proxy{
		listener:       listener,
		resolve:        options.Resolve,
		dial:           options.Dial,
		maxConnections: options.MaxConnections,
		idleTimeout:    options.IdleTimeout,
		connectTimeout: options.ConnectTimeout,
		open:           map[*idleConn]struct{}{},
	}
	if p.resolve == nil {
		p.resolve = defaultResolve
	}
	if p.dial == nil {
		p.dial = defaultDial
	}
	if p.maxConnections <= 0 {
		p.maxConnections = DefaultMaxConnections
	}
	if p.idleTimeout <= 0 {
		p.idleTimeout = DefaultIdleTimeout
	}
	if p.connectTimeout <= 0 {
		p.connectTimeout = DefaultConnectTimeout
	}
	p.ctx, p.cancel = context.WithCancel(context.Background())
	p.work.Add(1)
	go p.accept()
	return p, nil
}

// Close stops listening, ends every connection the proxy carries and waits for their handlers.
func (p *Proxy) Close() error {
	p.mu.Lock()
	if p.closed {
		p.mu.Unlock()
		return nil
	}
	p.closed = true
	open := make([]*idleConn, 0, len(p.open))
	for conn := range p.open {
		open = append(open, conn)
	}
	p.mu.Unlock()
	p.cancel()
	err := p.listener.Close()
	for _, conn := range open {
		_ = conn.Close()
	}
	p.work.Wait()
	if err != nil {
		return fmt.Errorf("egress proxy close: %w", err)
	}
	return nil
}

func (p *Proxy) accept() {
	defer p.work.Done()
	for {
		conn, err := p.listener.Accept()
		if err != nil {
			if p.ctx.Err() != nil || errors.Is(err, net.ErrClosed) {
				return
			}
			// A transient failure such as running out of descriptors; keep serving.
			time.Sleep(10 * time.Millisecond)
			continue
		}
		p.mu.Lock()
		full := p.clients >= p.maxConnections
		if !full {
			p.clients++
		}
		p.mu.Unlock()
		if full {
			_ = conn.Close()
			continue
		}
		client, ok := p.track(conn)
		if !ok {
			p.release()
			continue
		}
		p.work.Add(1)
		go func() {
			defer p.work.Done()
			defer p.release()
			defer client.Close()
			p.serve(client)
		}()
	}
}

func (p *Proxy) release() {
	p.mu.Lock()
	p.clients--
	p.mu.Unlock()
}

// refuse answers status and closes the connection.
func refuse(conn net.Conn, status int) {
	_, _ = fmt.Fprintf(conn, "HTTP/1.1 %d %s\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", status, statusText(status))
	_ = conn.Close()
}

func statusText(status int) string {
	if text := http.StatusText(status); text != "" {
		return text
	}
	return "unknown"
}

// serve reads requests from one client connection until it closes, a tunnel takes it over, or a request
// cannot keep it alive.
func (p *Proxy) serve(client *idleConn) {
	// A request head must fit in the read buffer, which bounds it to maxHeaderBytes.
	reader := bufio.NewReaderSize(client, maxHeaderBytes)
	first := true
	for {
		if first {
			_ = client.SetReadDeadline(time.Now().Add(p.connectTimeout))
		} else {
			_ = client.SetReadDeadline(time.Now().Add(keepAliveTimeout))
		}
		if _, err := reader.Peek(1); err != nil {
			if first && isTimeout(err) {
				refuse(client, http.StatusBadRequest)
			}
			return
		}
		if !first {
			_ = client.SetReadDeadline(time.Now().Add(p.connectTimeout))
		}
		head, err := peekHead(reader)
		if err != nil || !asciiLine(head[0]) {
			// Raw non-ASCII in the request line is refused as Node's HTTP parser refuses it; an
			// internationalized host arrives percent-encoded.
			refuse(client, http.StatusBadRequest)
			return
		}
		if strings.HasPrefix(head[0], "CONNECT ") {
			target, err := readTunnelHead(reader)
			_ = client.SetReadDeadline(time.Time{})
			if err != nil {
				refuse(client, http.StatusBadRequest)
				return
			}
			p.tunnel(client, reader, target)
			return
		}
		request, err := http.ReadRequest(reader)
		_ = client.SetReadDeadline(time.Time{})
		if err != nil {
			refuse(client, http.StatusBadRequest)
			return
		}
		if !p.forward(client, request, hasHostHeader(head[1:])) {
			return
		}
		first = false
	}
}

// asciiLine reports whether a request line holds only ASCII bytes.
func asciiLine(line string) bool {
	for i := 0; i < len(line); i++ {
		if line[i] >= 0x80 {
			return false
		}
	}
	return true
}

func isTimeout(err error) bool {
	var timeout interface{ Timeout() bool }
	return errors.As(err, &timeout) && timeout.Timeout()
}

// peekHead returns the lines of the next request head, up to its blank line, without consuming them. A head
// that does not fit in the read buffer is an error.
func peekHead(reader *bufio.Reader) ([]string, error) {
	for {
		buffered, err := reader.Peek(reader.Buffered())
		if err != nil {
			return nil, err
		}
		var lines []string
		for start := 0; start < len(buffered); {
			end := bytes.IndexByte(buffered[start:], '\n')
			if end < 0 {
				break
			}
			line := strings.TrimSuffix(string(buffered[start:start+end]), "\r")
			if line == "" && len(lines) > 0 {
				return lines, nil
			}
			lines = append(lines, line)
			start += end + 1
		}
		if _, err := reader.Peek(reader.Buffered() + 1); err != nil {
			return nil, err
		}
	}
}

// hasHostHeader reports whether the header lines carry a Host header.
func hasHostHeader(lines []string) bool {
	for _, line := range lines {
		if name, _, ok := strings.Cut(line, ":"); ok && strings.EqualFold(name, "host") {
			return true
		}
	}
	return false
}

// vet returns the address to connect to, or false when host is not a public destination. Names are
// resolved once, within the connect timeout, and every answer is vetted; IPv4 is preferred because a task
// session may have no IPv6 route.
func (p *Proxy) vet(host string) (string, bool) {
	name := host
	if len(name) >= 2 && name[0] == '[' && name[len(name)-1] == ']' {
		name = name[1 : len(name)-1]
	}
	if _, ok := parseIP(name); ok {
		return PublicAddress(name)
	}
	if !resolvableName(name) {
		return "", false
	}
	ctx, cancel := context.WithTimeout(p.ctx, p.connectTimeout)
	defer cancel()
	type answer struct {
		addresses []string
		err       error
	}
	answered := make(chan answer, 1)
	go func() {
		addresses, err := p.resolve(ctx, name)
		answered <- answer{addresses, err}
	}()
	var addresses []string
	select {
	case <-ctx.Done():
		return "", false
	case result := <-answered:
		if result.err != nil {
			return "", false
		}
		addresses = result.addresses
	}
	var vetted []string
	for _, address := range addresses {
		if public, ok := PublicAddress(address); ok {
			vetted = append(vetted, public)
		}
	}
	for _, address := range vetted {
		if ip, _ := netip.ParseAddr(address); ip.Is4() {
			return address, true
		}
	}
	if len(vetted) > 0 {
		return vetted[0], true
	}
	return "", false
}

// upstream connects to the vetted address only, within the connect timeout, and tracks the connection.
func (p *Proxy) upstream(address string, port int) (*idleConn, error) {
	ctx, cancel := context.WithTimeout(p.ctx, p.connectTimeout)
	defer cancel()
	conn, err := p.dial(ctx, address, port)
	if err != nil {
		return nil, fmt.Errorf("egress proxy connect: %w", err)
	}
	if conn == nil {
		return nil, errors.New("egress proxy connect: no connection")
	}
	tracked, ok := p.track(conn)
	if !ok {
		return nil, errors.New("egress proxy connect: proxy closed")
	}
	return tracked, nil
}

// port parses a destination port of one to five digits between 1 and 65535.
func port(value string) (int, bool) {
	if len(value) < 1 || len(value) > 5 {
		return 0, false
	}
	for _, c := range value {
		if c < '0' || c > '9' {
			return 0, false
		}
	}
	number, _ := strconv.Atoi(value)
	return number, number >= 1 && number <= 65535
}
