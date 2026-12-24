package egress

import (
	"bufio"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"net/http/httputil"
	"net/url"
	"strconv"
	"strings"
	"time"
)

// hopByHop are the headers that describe one connection and are never forwarded.
var hopByHop = map[string]bool{
	"connection":          true,
	"keep-alive":          true,
	"proxy-authenticate":  true,
	"proxy-authorization": true,
	"proxy-connection":    true,
	"te":                  true,
	"trailer":             true,
	"upgrade":             true,
}

// forwardedHeaders drops the hop-by-hop headers, those the Connection header lists, and the ones the proxy
// frames itself.
func forwardedHeaders(header http.Header) http.Header {
	listed := map[string]bool{}
	for _, value := range header.Values("Connection") {
		for _, name := range strings.Split(value, ",") {
			listed[strings.ToLower(strings.TrimSpace(name))] = true
		}
	}
	kept := http.Header{}
	for name, values := range header {
		lower := strings.ToLower(name)
		if hopByHop[lower] || listed[lower] || lower == "host" || lower == "content-length" ||
			lower == "transfer-encoding" {
			continue
		}
		kept[name] = values
	}
	return kept
}

func hasToken(header http.Header, name, token string) bool {
	for _, value := range header.Values(name) {
		for _, part := range strings.Split(value, ",") {
			if strings.EqualFold(strings.TrimSpace(part), token) {
				return true
			}
		}
	}
	return false
}

// forward relays an absolute-URI http request to the vetted address of its host and the answer back. It
// reports whether the client connection can carry another request.
func (p *Proxy) forward(client *idleConn, request *http.Request, hasHost bool) bool {
	if request.Header.Get("Upgrade") != "" && hasToken(request.Header, "Connection", "upgrade") {
		refuse(client, http.StatusNotImplemented)
		return false
	}
	if !hasHost && request.ProtoAtLeast(1, 1) {
		refuse(client, http.StatusBadRequest)
		return false
	}
	if expect := request.Header.Get("Expect"); expect != "" {
		if !strings.EqualFold(expect, "100-continue") {
			refuse(client, http.StatusExpectationFailed)
			return false
		}
		if _, err := io.WriteString(client, "HTTP/1.1 100 Continue\r\n\r\n"); err != nil {
			return false
		}
	}
	target, ok := forwardTarget(request.RequestURI)
	if !ok {
		refuse(client, http.StatusBadRequest)
		return false
	}
	address, ok := p.vet(target.hostname)
	if !ok {
		refuse(client, http.StatusForbidden)
		return false
	}
	remote, err := p.upstream(address, target.port)
	if err != nil {
		refuse(client, http.StatusBadGateway)
		return false
	}
	defer remote.Close()

	sent := make(chan bool, 1)
	p.work.Add(1)
	go func() {
		defer p.work.Done()
		sent <- writeUpstream(remote, request, target)
	}()

	response, err := readUpstream(bufio.NewReader(remote), request.Method)
	if err != nil {
		refuse(client, http.StatusBadGateway)
		return false
	}
	keepAlive := !request.Close && request.ProtoAtLeast(1, 1)
	keepAlive, err = writeResponse(client, request, response, keepAlive)
	_ = remote.Close()
	if err != nil {
		_ = client.Close()
		return false
	}
	// Another request may follow only once this one's body was read completely. Without a body the writer
	// cannot wait on the client, so it is awaited; a body still arriving ends the connection instead.
	if request.Body == nil || request.Body == http.NoBody {
		return keepAlive && <-sent
	}
	select {
	case complete := <-sent:
		return keepAlive && complete
	default:
		return false
	}
}

type forwardDestination struct {
	hostname string // as vetted: lowercased, IPv4 normalized, IPv6 bracketed
	host     string // the Host header: hostname and a non-default port
	port     int
	path     string // path and query
}

// forwardTarget reads an absolute http URI. HTTPS, credentials, invalid hosts and invalid ports are refused
// because the proxy cannot vet them or would have to originate the connection itself.
func forwardTarget(raw string) (forwardDestination, bool) {
	parsed, err := url.Parse(raw)
	if err != nil || parsed.Scheme != "http" || parsed.Opaque != "" {
		return forwardDestination{}, false
	}
	if parsed.User != nil {
		password, _ := parsed.User.Password()
		if parsed.User.Username() != "" || password != "" {
			return forwardDestination{}, false
		}
	}
	destination := 80
	if text := parsed.Port(); text != "" {
		number, err := strconv.Atoi(text)
		if err != nil || number < 1 || number > 65535 {
			return forwardDestination{}, false
		}
		destination = number
	}
	hostname := parsed.Hostname()
	if strings.Contains(hostname, ":") {
		hostname = "[" + hostname + "]"
	}
	hostname, err = urlHostname(hostname)
	if err != nil {
		return forwardDestination{}, false
	}
	host := hostname
	if destination != 80 {
		host = net.JoinHostPort(strings.Trim(hostname, "[]"), strconv.Itoa(destination))
	}
	path := removeDotSegments(parsed.EscapedPath())
	if parsed.RawQuery != "" {
		path += "?" + parsed.RawQuery
	}
	return forwardDestination{hostname: hostname, host: host, port: destination, path: path}, true
}

// removeDotSegments resolves "." and ".." path segments, including their percent-encoded forms, and gives
// an empty path as "/".
func removeDotSegments(path string) string {
	if path == "" {
		return "/"
	}
	segments := strings.Split(strings.TrimPrefix(path, "/"), "/")
	var out []string
	for i, segment := range segments {
		last := i == len(segments)-1
		switch strings.ReplaceAll(strings.ToLower(segment), "%2e", ".") {
		case ".":
			if last {
				out = append(out, "")
			}
		case "..":
			if len(out) > 0 {
				out = out[:len(out)-1]
			}
			if last {
				out = append(out, "")
			}
		default:
			out = append(out, segment)
		}
	}
	return "/" + strings.Join(out, "/")
}

// writeUpstream sends the request with Connection: close and its body, and reports whether the body was read
// completely.
func writeUpstream(remote *idleConn, request *http.Request, target forwardDestination) bool {
	var head strings.Builder
	fmt.Fprintf(&head, "%s %s HTTP/1.1\r\nHost: %s\r\n", request.Method, target.path, target.host)
	_ = forwardedHeaders(request.Header).Write(&head)
	chunked := len(request.TransferEncoding) > 0 && request.TransferEncoding[0] == "chunked"
	switch {
	case chunked:
		head.WriteString("Transfer-Encoding: chunked\r\n")
	case request.Header.Get("Content-Length") != "" || request.ContentLength > 0:
		fmt.Fprintf(&head, "Content-Length: %d\r\n", request.ContentLength)
	}
	head.WriteString("Connection: close\r\n\r\n")
	if _, err := io.WriteString(remote, head.String()); err != nil {
		return false
	}
	if request.Body == nil || request.Body == http.NoBody {
		return true
	}
	if !chunked {
		_, err := io.Copy(remote, request.Body)
		return err == nil
	}
	body := httputil.NewChunkedWriter(remote)
	if _, err := io.Copy(body, request.Body); err != nil {
		return false
	}
	if err := body.Close(); err != nil {
		return false
	}
	_, err := io.WriteString(remote, "\r\n")
	return err == nil
}

var errUpgradeAnswer = errors.New("upstream switched protocols")

// readUpstream reads the final answer, skipping interim 1xx answers.
func readUpstream(reader *bufio.Reader, method string) (*http.Response, error) {
	for {
		response, err := http.ReadResponse(reader, &http.Request{Method: method})
		if err != nil {
			return nil, fmt.Errorf("egress proxy response: %w", err)
		}
		if response.StatusCode == http.StatusSwitchingProtocols {
			return nil, errUpgradeAnswer
		}
		if response.StatusCode >= 200 {
			return response, nil
		}
	}
}

// writeResponse relays the answer's status, forwarded headers and body to the client. A body of known length
// is relayed as is; any other body is chunked for HTTP/1.1 clients and ends the connection otherwise. It
// returns whether the connection stays open.
func writeResponse(client *idleConn, request *http.Request, response *http.Response, keepAlive bool) (bool, error) {
	defer response.Body.Close()
	header := forwardedHeaders(response.Header)
	noBody := request.Method == http.MethodHead || response.StatusCode == http.StatusNoContent ||
		response.StatusCode == http.StatusNotModified
	length := response.Header.Get("Content-Length")
	chunked := false
	switch {
	case noBody:
		if length != "" {
			header.Set("Content-Length", length)
		}
	case response.ContentLength >= 0 && length != "":
		header.Set("Content-Length", length)
	case keepAlive:
		chunked = true
		header.Set("Transfer-Encoding", "chunked")
	default:
		keepAlive = false
	}
	if header.Get("Date") == "" {
		header.Set("Date", time.Now().UTC().Format(http.TimeFormat))
	}
	if keepAlive {
		header.Set("Connection", "keep-alive")
		header.Set("Keep-Alive", "timeout="+strconv.Itoa(int(keepAliveTimeout/time.Second)))
	} else {
		header.Set("Connection", "close")
	}
	writer := bufio.NewWriter(client)
	fmt.Fprintf(writer, "HTTP/1.1 %d %s\r\n", response.StatusCode, statusText(response.StatusCode))
	_ = header.Write(writer)
	_, _ = writer.WriteString("\r\n")
	if err := writer.Flush(); err != nil {
		return false, fmt.Errorf("egress proxy answer: %w", err)
	}
	if noBody {
		return keepAlive, nil
	}
	if !chunked {
		if _, err := io.Copy(client, response.Body); err != nil {
			return false, fmt.Errorf("egress proxy answer: %w", err)
		}
		return keepAlive, nil
	}
	chunks := httputil.NewChunkedWriter(client)
	if _, err := io.Copy(chunks, response.Body); err != nil {
		return false, fmt.Errorf("egress proxy answer: %w", err)
	}
	if err := chunks.Close(); err != nil {
		return false, fmt.Errorf("egress proxy answer: %w", err)
	}
	if _, err := io.WriteString(client, "\r\n"); err != nil {
		return false, fmt.Errorf("egress proxy answer: %w", err)
	}
	return keepAlive, nil
}
