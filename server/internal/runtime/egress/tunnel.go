package egress

import (
	"bufio"
	"errors"
	"io"
	"net/http"
	"net/textproto"
	"regexp"
	"strings"
)

// connectTarget is a CONNECT authority: a bracketed IPv6 literal or a host without separators, and a port.
var connectTarget = regexp.MustCompile(`^(\[[0-9A-Fa-f:.]+\]|[^\t\n\v\f\r \x{a0}:/\[\]@]+):(\d{1,5})$`)

// readTunnelHead reads a CONNECT request head and returns its request target.
func readTunnelHead(reader *bufio.Reader) (string, error) {
	text := textproto.NewReader(reader)
	line, err := text.ReadLine()
	if err != nil {
		return "", err
	}
	parts := strings.Split(line, " ")
	if len(parts) != 3 || parts[0] != "CONNECT" || parts[1] == "" ||
		(parts[2] != "HTTP/1.1" && parts[2] != "HTTP/1.0") {
		return "", errors.New("malformed CONNECT request line")
	}
	if _, err := text.ReadMIMEHeader(); err != nil {
		return "", err
	}
	return latin1(parts[1]), nil
}

// latin1 reads each byte as one character, the way an HTTP server exposes a raw request target.
func latin1(raw string) string {
	runes := make([]rune, len(raw))
	for i := 0; i < len(raw); i++ {
		runes[i] = rune(raw[i])
	}
	return string(runes)
}

// tunnel connects a CONNECT request to the vetted address of its target and relays bytes both ways. Bytes
// the client sent after the request head are relayed first.
func (p *Proxy) tunnel(client *idleConn, reader *bufio.Reader, target string) {
	match := connectTarget.FindStringSubmatch(target)
	if match == nil {
		refuse(client, http.StatusBadRequest)
		return
	}
	destination, ok := port(match[2])
	if !ok {
		refuse(client, http.StatusBadRequest)
		return
	}
	address, ok := p.vet(match[1])
	if !ok {
		refuse(client, http.StatusForbidden)
		return
	}
	remote, err := p.upstream(address, destination)
	if err != nil {
		refuse(client, http.StatusBadGateway)
		return
	}
	defer remote.Close()
	if _, err := io.WriteString(client, "HTTP/1.1 200 Connection Established\r\n\r\n"); err != nil {
		return
	}
	sent := make(chan struct{})
	go func() {
		defer close(sent)
		if _, err := io.Copy(remote, reader); err != nil {
			_ = remote.Close()
			_ = client.Close()
			return
		}
		// The client finished sending; the destination may still answer.
		remote.closeWrite()
	}()
	_, _ = io.Copy(client, remote)
	_ = client.Close()
	_ = remote.Close()
	<-sent
}
