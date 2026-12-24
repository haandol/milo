package egress

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/url"
	"os"
	"path/filepath"
	"reflect"
	"strconv"
	"strings"
	"sync"
	"testing"
	"time"
)

// public is a public-looking address the injected dialer maps to a local test server.
const public = "93.184.216.34"

type dialled struct {
	address string
	port    int
}

type fixture struct {
	socketPath string

	mu          sync.Mutex
	resolutions []string
	connections []dialled
}

func (f *fixture) resolved() []string {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]string(nil), f.resolutions...)
}

func (f *fixture) dialled() []dialled {
	f.mu.Lock()
	defer f.mu.Unlock()
	return append([]dialled(nil), f.connections...)
}

// listen starts a TCP server on loopback that serves each connection with serve.
func listen(t *testing.T, serve func(net.Conn)) int {
	t.Helper()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = listener.Close() })
	go func() {
		for {
			conn, err := listener.Accept()
			if err != nil {
				return
			}
			go serve(conn)
		}
	}()
	return listener.Addr().(*net.TCPAddr).Port
}

// origin starts an HTTP server that reports the request it received.
func origin(t *testing.T, body func(*http.Request) string) int {
	t.Helper()
	listener, err := net.Listen("tcp", "127.0.0.1:0")
	if err != nil {
		t.Fatal(err)
	}
	server := &http.Server{Handler: http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		_, _ = io.WriteString(w, body(r))
	})}
	go func() { _ = server.Serve(listener) }()
	t.Cleanup(func() { _ = server.Close() })
	return listener.Addr().(*net.TCPAddr).Port
}

// socketPath is a short Unix socket path; test temporary directories can exceed the socket path limit.
func socketPath(t *testing.T) string {
	t.Helper()
	directory, err := os.MkdirTemp("", "milo-egress-")
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = os.RemoveAll(directory) })
	return filepath.Join(directory, "proxy.sock")
}

// startProxy starts a proxy whose resolver answers from names and whose dialer reaches local servers for the
// public address only: port 443 reaches an echo server and anything else an HTTP origin.
func startProxy(t *testing.T, names map[string]func() []string, configure ...func(*Options)) *fixture {
	t.Helper()
	httpPort := origin(t, func(r *http.Request) string {
		return fmt.Sprintf("registry-ok %s %s %s", r.Method, r.RequestURI, r.Host)
	})
	tunnelPort := listen(t, func(conn net.Conn) {
		defer conn.Close()
		_, _ = io.Copy(conn, conn)
	})
	f := &fixture{socketPath: socketPath(t)}
	options := Options{
		SocketPath: f.socketPath,
		Resolve: func(_ context.Context, host string) ([]string, error) {
			f.mu.Lock()
			f.resolutions = append(f.resolutions, host)
			f.mu.Unlock()
			answer, ok := names[host]
			if !ok {
				return nil, errors.New("not found")
			}
			return answer(), nil
		},
		Dial: func(ctx context.Context, address string, port int) (net.Conn, error) {
			f.mu.Lock()
			f.connections = append(f.connections, dialled{address, port})
			f.mu.Unlock()
			// Only the vetted public address is ever dialled; anything else would be a test failure.
			if address != public {
				return nil, errors.New("unexpected destination")
			}
			local := httpPort
			if port == 443 {
				local = tunnelPort
			}
			var dialer net.Dialer
			return dialer.DialContext(ctx, "tcp", net.JoinHostPort("127.0.0.1", strconv.Itoa(local)))
		},
	}
	for _, apply := range configure {
		apply(&options)
	}
	proxy, err := Start(context.Background(), options)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = proxy.Close() })
	return f
}

func answers(addresses ...string) func() []string { return func() []string { return addresses } }

// tunnel sends a CONNECT request for target and returns the answer's status and the connection after its head.
func tunnel(t *testing.T, socketPath, target string) (int, net.Conn) {
	t.Helper()
	conn, err := net.Dial("unix", socketPath)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = conn.Close() })
	if _, err := fmt.Fprintf(conn, "CONNECT %s HTTP/1.1\r\nHost: %s\r\n\r\n", target, target); err != nil {
		t.Fatal(err)
	}
	_ = conn.SetReadDeadline(time.Now().Add(5 * time.Second))
	var head []byte
	one := make([]byte, 1)
	for !strings.HasSuffix(string(head), "\r\n\r\n") {
		if _, err := conn.Read(one); err != nil {
			t.Fatalf("reading the answer to CONNECT %s: %v (read %q)", target, err, head)
		}
		head = append(head, one[0])
	}
	_ = conn.SetReadDeadline(time.Time{})
	fields := strings.Fields(string(head))
	if len(fields) < 2 {
		t.Fatalf("malformed answer %q", head)
	}
	status, err := strconv.Atoi(fields[1])
	if err != nil {
		t.Fatalf("malformed answer %q", head)
	}
	return status, conn
}

// get sends an absolute-URI GET for rawURL to the proxy and returns the status and body.
func get(t *testing.T, socketPath, rawURL string) (int, string) {
	t.Helper()
	// The Host header does not decide the destination; a target Go cannot parse still gets one.
	host := "unparsed.example"
	if parsed, err := url.Parse(rawURL); err == nil {
		host = parsed.Host
	}
	conn, err := net.Dial("unix", socketPath)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	_ = conn.SetDeadline(time.Now().Add(5 * time.Second))
	if _, err := fmt.Fprintf(conn, "GET %s HTTP/1.1\r\nHost: %s\r\n\r\n", rawURL, host); err != nil {
		t.Fatal(err)
	}
	response, err := http.ReadResponse(bufio.NewReader(conn), nil)
	if err != nil {
		t.Fatalf("reading the answer to GET %s: %v", rawURL, err)
	}
	defer response.Body.Close()
	body, err := io.ReadAll(response.Body)
	if err != nil {
		t.Fatalf("reading the body of GET %s: %v", rawURL, err)
	}
	return response.StatusCode, string(body)
}

func TestTunnelsToPublicNameThroughTheAddressItResolved(t *testing.T) {
	f := startProxy(t, map[string]func() []string{"registry.example.test": answers(public)})
	status, conn := tunnel(t, f.socketPath, "registry.example.test:443")
	if status != 200 {
		t.Fatalf("status = %d, want 200", status)
	}
	if _, err := io.WriteString(conn, "ping"); err != nil {
		t.Fatal(err)
	}
	echoed := make([]byte, 4)
	_ = conn.SetReadDeadline(time.Now().Add(5 * time.Second))
	if _, err := io.ReadFull(conn, echoed); err != nil || string(echoed) != "ping" {
		t.Fatalf("echoed %q, %v; want ping", echoed, err)
	}
	_ = conn.Close()
	if got := f.resolved(); !reflect.DeepEqual(got, []string{"registry.example.test"}) {
		t.Errorf("resolutions = %v", got)
	}
	// The dialer receives the vetted address, never the name, so a later resolution cannot redirect it.
	if got := f.dialled(); !reflect.DeepEqual(got, []dialled{{public, 443}}) {
		t.Errorf("connections = %v", got)
	}
}

func TestForwardsAbsoluteURIRequestToPublicNameKeepingItsHost(t *testing.T) {
	f := startProxy(t, map[string]func() []string{"registry.example.test": answers(public)})
	status, body := get(t, f.socketPath, "http://registry.example.test/pkg?version=1")
	if status != 200 || body != "registry-ok GET /pkg?version=1 registry.example.test" {
		t.Errorf("got %d %q", status, body)
	}
	if got := f.dialled(); !reflect.DeepEqual(got, []dialled{{public, 80}}) {
		t.Errorf("connections = %v", got)
	}
}

func TestRefusesTunnelToNonPublicDestinationWithoutDiallingIt(t *testing.T) {
	names := map[string]func() []string{
		"localhost":             answers("127.0.0.1", "::1"),
		"metadata.example.test": answers("169.254.169.254"),
		"loopback.example.test": answers("127.0.0.1"),
		"private.example.test":  answers("10.1.2.3", "192.168.0.10"),
		"mapped.example.test":   answers("::ffff:10.0.0.1"),
	}
	for _, target := range []string{
		"127.0.0.1:443",
		"localhost:443",
		"[::1]:443",
		"169.254.169.254:80",
		"169.254.170.2:80",
		"10.0.0.1:443",
		"172.16.0.1:443",
		"192.168.0.1:443",
		"100.64.0.1:443",
		"[fe80::1]:443",
		"[fc00::1]:443",
		"[::ffff:10.0.0.1]:443",
		"[::ffff:127.0.0.1]:443",
		"metadata.example.test:80",
		"loopback.example.test:443",
		"private.example.test:443",
		"mapped.example.test:443",
		"2130706433:443",
		"0x7f000001:443",
		"127.1:443",
		"unknown.example.test:443",
	} {
		t.Run(target, func(t *testing.T) {
			f := startProxy(t, names)
			status, conn := tunnel(t, f.socketPath, target)
			_ = conn.Close()
			if status != 403 {
				t.Errorf("status = %d, want 403", status)
			}
			if got := f.dialled(); len(got) != 0 {
				t.Errorf("connections = %v, want none", got)
			}
		})
	}
}

func TestRefusesAbsoluteURIRequestToNonPublicDestination(t *testing.T) {
	for _, target := range []string{
		"http://169.254.169.254/latest/meta-data/iam/security-credentials/",
		"http://169.254.170.2/v2/credentials",
		"http://127.0.0.1:1/v1/responses",
		"http://[::1]/",
		"http://metadata.example.test/",
	} {
		t.Run(target, func(t *testing.T) {
			f := startProxy(t, map[string]func() []string{"metadata.example.test": answers("169.254.169.254")})
			if status, _ := get(t, f.socketPath, target); status != 403 {
				t.Errorf("status = %d, want 403", status)
			}
			if got := f.dialled(); len(got) != 0 {
				t.Errorf("connections = %v, want none", got)
			}
		})
	}
}

func TestRefusesRequestsItCannotVetOrWouldHaveToOriginate(t *testing.T) {
	f := startProxy(t, map[string]func() []string{"registry.example.test": answers(public)})
	if status, _ := get(t, f.socketPath, "https://registry.example.test/"); status != 400 {
		t.Errorf("https status = %d, want 400", status)
	}
	if status, _ := get(t, f.socketPath, "http://user:secret@registry.example.test/"); status != 400 {
		t.Errorf("credentials status = %d, want 400", status)
	}
	status, conn := tunnel(t, f.socketPath, "registry.example.test")
	_ = conn.Close()
	if status != 400 {
		t.Errorf("tunnel without a port status = %d, want 400", status)
	}
	if got := f.dialled(); len(got) != 0 {
		t.Errorf("connections = %v, want none", got)
	}
}

func TestUsesOnlyPublicAnswerAndResolvesOncePerRequestAgainstRebinding(t *testing.T) {
	var mu sync.Mutex
	calls := 0
	// A rebinding resolver answers public first and loopback afterwards; the proxy never asks twice.
	f := startProxy(t, map[string]func() []string{
		"mixed.example.test": answers("10.0.0.5", public),
		"rebind.example.test": func() []string {
			mu.Lock()
			defer mu.Unlock()
			calls++
			if calls == 1 {
				return []string{public}
			}
			return []string{"127.0.0.1"}
		},
	})
	status, conn := tunnel(t, f.socketPath, "mixed.example.test:443")
	_ = conn.Close()
	if status != 200 {
		t.Errorf("mixed tunnel status = %d, want 200", status)
	}
	if status, _ := get(t, f.socketPath, "http://rebind.example.test/one"); status != 200 {
		t.Errorf("first request status = %d, want 200", status)
	}
	rebind := 0
	for _, name := range f.resolved() {
		if name == "rebind.example.test" {
			rebind++
		}
	}
	if rebind != 1 {
		t.Errorf("rebind.example.test resolved %d times, want 1", rebind)
	}
	// The next request resolves again, sees the loopback answer and is refused without dialling it.
	if status, _ := get(t, f.socketPath, "http://rebind.example.test/two"); status != 403 {
		t.Errorf("second request status = %d, want 403", status)
	}
	connections := f.dialled()
	for _, connection := range connections {
		if connection.address != public {
			t.Errorf("dialled %v", connection)
		}
	}
	if len(connections) != 2 {
		t.Errorf("connections = %v, want 2", connections)
	}
}

// The filtering a workspace hook sees: a public registry is reached, while the metadata and credential
// endpoints and a name with only private answers are refused, and only the public address is dialled.
func TestRefusesHookFetchesToMetadataCredentialsAndPrivateNames(t *testing.T) {
	f := startProxy(t, map[string]func() []string{
		"registry.example.test": answers(public),
		"internal.example.test": answers("10.0.0.8"),
	})
	if status, body := get(t, f.socketPath, "http://registry.example.test/pkg"); status != 200 ||
		!strings.HasPrefix(body, "registry-ok ") {
		t.Errorf("registry: %d %q", status, body)
	}
	for _, target := range []string{
		"http://169.254.169.254/latest/meta-data/",
		"http://169.254.170.2/v2/credentials",
		"http://internal.example.test/",
	} {
		if status, _ := get(t, f.socketPath, target); status != 403 {
			t.Errorf("%s status = %d, want 403", target, status)
		}
	}
	addresses := []string{}
	for _, connection := range f.dialled() {
		addresses = append(addresses, connection.address)
	}
	if !reflect.DeepEqual(addresses, []string{public}) {
		t.Errorf("dialled %v, want only %s", addresses, public)
	}
}

func TestRefusesProtocolUpgrades(t *testing.T) {
	f := startProxy(t, map[string]func() []string{"registry.example.test": answers(public)})
	conn, err := net.Dial("unix", f.socketPath)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	_ = conn.SetDeadline(time.Now().Add(5 * time.Second))
	_, _ = io.WriteString(conn, "GET http://registry.example.test/ HTTP/1.1\r\nHost: registry.example.test\r\n"+
		"Connection: Upgrade\r\nUpgrade: websocket\r\n\r\n")
	response, err := http.ReadResponse(bufio.NewReader(conn), nil)
	if err != nil {
		t.Fatal(err)
	}
	if response.StatusCode != 501 {
		t.Errorf("status = %d, want 501", response.StatusCode)
	}
	if got := f.dialled(); len(got) != 0 {
		t.Errorf("connections = %v, want none", got)
	}
}

func TestAnswersBadGatewayWhenTheVettedAddressCannotBeReached(t *testing.T) {
	f := startProxy(t, map[string]func() []string{"registry.example.test": answers(public)},
		func(options *Options) {
			options.Dial = func(context.Context, string, int) (net.Conn, error) {
				return nil, errors.New("connection refused")
			}
		})
	status, conn := tunnel(t, f.socketPath, "registry.example.test:443")
	_ = conn.Close()
	if status != 502 {
		t.Errorf("tunnel status = %d, want 502", status)
	}
	if status, _ := get(t, f.socketPath, "http://registry.example.test/"); status != 502 {
		t.Errorf("forward status = %d, want 502", status)
	}
}

func TestRefusesNameWhoseResolutionTimesOut(t *testing.T) {
	f := startProxy(t, nil, func(options *Options) {
		options.ConnectTimeout = 50 * time.Millisecond
		options.Resolve = func(ctx context.Context, _ string) ([]string, error) {
			// A resolver that never answers on its own.
			time.Sleep(time.Second)
			return []string{public}, nil
		}
	})
	started := time.Now()
	status, conn := tunnel(t, f.socketPath, "slow.example.test:443")
	_ = conn.Close()
	if status != 403 {
		t.Errorf("status = %d, want 403", status)
	}
	if elapsed := time.Since(started); elapsed > 900*time.Millisecond {
		t.Errorf("refusal took %v; the resolution timeout was not applied", elapsed)
	}
}

func TestClosesTunnelWithoutTrafficAfterTheIdleTimeout(t *testing.T) {
	f := startProxy(t, map[string]func() []string{"registry.example.test": answers(public)},
		func(options *Options) { options.IdleTimeout = 100 * time.Millisecond })
	status, conn := tunnel(t, f.socketPath, "registry.example.test:443")
	if status != 200 {
		t.Fatalf("status = %d, want 200", status)
	}
	_ = conn.SetReadDeadline(time.Now().Add(5 * time.Second))
	if _, err := conn.Read(make([]byte, 1)); !errors.Is(err, io.EOF) {
		t.Errorf("read after idling = %v, want the proxy to close the tunnel", err)
	}
}

func TestClosesConnectionsBeyondTheLimit(t *testing.T) {
	f := startProxy(t, map[string]func() []string{"registry.example.test": answers(public)},
		func(options *Options) { options.MaxConnections = 1 })
	status, held := tunnel(t, f.socketPath, "registry.example.test:443")
	if status != 200 {
		t.Fatalf("status = %d, want 200", status)
	}
	extra, err := net.Dial("unix", f.socketPath)
	if err != nil {
		t.Fatal(err)
	}
	defer extra.Close()
	_ = extra.SetReadDeadline(time.Now().Add(5 * time.Second))
	if _, err := extra.Read(make([]byte, 1)); !errors.Is(err, io.EOF) {
		t.Errorf("read on a connection beyond the limit = %v, want it closed", err)
	}
	_ = held.Close()
}

func TestCloseEndsEveryConnection(t *testing.T) {
	httpPort := listen(t, func(conn net.Conn) {
		defer conn.Close()
		_, _ = io.Copy(conn, conn)
	})
	path := socketPath(t)
	proxy, err := Start(context.Background(), Options{
		SocketPath: path,
		Resolve:    func(context.Context, string) ([]string, error) { return []string{public}, nil },
		Dial: func(ctx context.Context, _ string, _ int) (net.Conn, error) {
			var dialer net.Dialer
			return dialer.DialContext(ctx, "tcp", net.JoinHostPort("127.0.0.1", strconv.Itoa(httpPort)))
		},
	})
	if err != nil {
		t.Fatal(err)
	}
	status, conn := tunnel(t, path, "registry.example.test:443")
	if status != 200 {
		t.Fatalf("status = %d, want 200", status)
	}
	if err := proxy.Close(); err != nil {
		t.Fatal(err)
	}
	_ = conn.SetReadDeadline(time.Now().Add(5 * time.Second))
	if _, err := conn.Read(make([]byte, 1)); !errors.Is(err, io.EOF) {
		t.Errorf("read after Close = %v, want the tunnel closed", err)
	}
	if _, err := net.Dial("unix", path); err == nil {
		t.Error("the proxy still accepts connections after Close")
	}
}

// A client library reads a numeric URL host as IPv4, so the proxy vets the address it denotes.
func TestReadsNumericURLHostsAsTheIPv4AddressTheyDenote(t *testing.T) {
	f := startProxy(t, nil)
	for _, target := range []string{"http://2130706433/", "http://0x7f.1/", "http://0177.0.0.1/", "http://169.254.43518/"} {
		if status, _ := get(t, f.socketPath, target); status != 403 {
			t.Errorf("%s status = %d, want 403", target, status)
		}
	}
	if status, _ := get(t, f.socketPath, "http://1.2.3.999999999999/"); status != 400 {
		t.Errorf("an invalid numeric host status = %d, want 400", status)
	}
	if len(f.dialled()) != 0 {
		t.Fatalf("connections = %v, want none", f.dialled())
	}
	// 1572395042 is the public address in decimal; the origin sees the normalized host.
	status, body := get(t, f.socketPath, "http://1572395042/a/./b/../c")
	if status != 200 || body != "registry-ok GET /a/c "+public {
		t.Errorf("got %d %q", status, body)
	}
	if got := f.dialled(); !reflect.DeepEqual(got, []dialled{{public, 80}}) {
		t.Errorf("connections = %v", got)
	}
}

func TestRelaysRequestBodiesAndStreamedAnswersOnAKeptAliveConnection(t *testing.T) {
	originPort := origin(t, func(r *http.Request) string {
		body, _ := io.ReadAll(r.Body)
		return fmt.Sprintf("%s %s %s", r.Method, r.Header.Get("Connection"), body)
	})
	streamed := listen(t, func(conn net.Conn) {
		defer conn.Close()
		_, _ = http.ReadRequest(bufio.NewReader(conn))
		// An answer without a length, delimited by closing the connection.
		_, _ = io.WriteString(conn, "HTTP/1.1 200 OK\r\nConnection: close\r\nX-Kept: yes\r\n\r\nstreamed body")
	})
	f := startProxy(t, map[string]func() []string{"registry.example.test": answers(public)},
		func(options *Options) {
			options.Dial = func(ctx context.Context, _ string, port int) (net.Conn, error) {
				local := originPort
				if port == 8080 {
					local = streamed
				}
				var dialer net.Dialer
				return dialer.DialContext(ctx, "tcp", net.JoinHostPort("127.0.0.1", strconv.Itoa(local)))
			}
		})
	conn, err := net.Dial("unix", f.socketPath)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	_ = conn.SetDeadline(time.Now().Add(5 * time.Second))
	reader := bufio.NewReader(conn)
	_, _ = io.WriteString(conn, "POST http://registry.example.test/upload HTTP/1.1\r\nHost: registry.example.test\r\n"+
		"Content-Length: 5\r\n\r\nhello")
	response, err := http.ReadResponse(reader, nil)
	if err != nil {
		t.Fatal(err)
	}
	body, _ := io.ReadAll(response.Body)
	// The proxy asks the destination to close its connection and keeps the client's open.
	if response.StatusCode != 200 || string(body) != "POST close hello" || response.Close {
		t.Errorf("got %d %q close=%v", response.StatusCode, body, response.Close)
	}
	_, _ = io.WriteString(conn, "GET http://registry.example.test:8080/stream HTTP/1.1\r\nHost: registry.example.test:8080\r\n\r\n")
	response, err = http.ReadResponse(reader, nil)
	if err != nil {
		t.Fatal(err)
	}
	body, _ = io.ReadAll(response.Body)
	if response.StatusCode != 200 || string(body) != "streamed body" || response.Header.Get("X-Kept") != "yes" {
		t.Errorf("got %d %q %v", response.StatusCode, body, response.Header)
	}
	if len(response.TransferEncoding) == 0 || response.TransferEncoding[0] != "chunked" || response.Close {
		t.Errorf("a body without a length is relayed chunked on the kept-alive connection: %v close=%v",
			response.TransferEncoding, response.Close)
	}
}

// A URL host is read as a WHATWG URL parser reads it: percent-decoded, mapped and converted to its ASCII form
// (UTS #46, nontransitional, with the bidi and joiner rules), so the proxy vets and resolves the name a client
// library would look up. A host the conversion rejects, or raw non-ASCII in the request line, is a bad request.
func TestReadsInternationalizedURLHostsAsTheASCIINameTheyDenote(t *testing.T) {
	for _, tc := range []struct {
		target   string
		status   int
		resolved []string
	}{
		{"http://b%C3%BCcher.example/", 200, []string{"xn--bcher-kva.example"}},
		{"http://B%C3%9CCHER.example/", 200, []string{"xn--bcher-kva.example"}},
		{"http://fa%C3%9F.de/", 200, []string{"xn--fa-hia.de"}},
		{"http://%F0%9F%98%80.example/", 200, []string{"xn--e28h.example"}},
		{"http://%EF%BC%A1.example/", 200, []string{"a.example"}},
		{"http://a%E3%80%82example/", 200, []string{"a.example"}},
		{"http://xn--bcher-kva.example/", 200, []string{"xn--bcher-kva.example"}},
		{"http://a%E2%80%8Db.example/", 400, nil},
		{"http://%D8%A7%D9%84a.example/", 400, nil},
		{"http://a%20b.example/", 400, nil},
		{"http://Bücher.example/", 400, nil},
		{"http://%E2%80%8B.example/", 403, nil},
		{"http://%EF%BC%91%EF%BC%92%EF%BC%97.0.0.1/", 403, nil},
	} {
		names := map[string]func() []string{}
		for _, name := range tc.resolved {
			names[name] = answers(public)
		}
		f := startProxy(t, names)
		status, _ := get(t, f.socketPath, tc.target)
		if status != tc.status {
			t.Errorf("%s status = %d, want %d", tc.target, status, tc.status)
		}
		if got := f.resolved(); !reflect.DeepEqual(got, tc.resolved) {
			t.Errorf("%s resolutions = %v, want %v", tc.target, got, tc.resolved)
		}
	}
}
