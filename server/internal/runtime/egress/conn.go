package egress

import (
	"math"
	"net"
	"sync"
	"time"
)

// idleConn closes its connection when neither a read nor a write moved data for the idle timeout.
type idleConn struct {
	net.Conn
	timeout time.Duration
	timer   *time.Timer
	once    sync.Once
	closed  func()
}

func newIdleConn(conn net.Conn, timeout time.Duration, closed func()) *idleConn {
	c := &idleConn{Conn: conn, timeout: timeout, closed: closed}
	// The timer starts only once it is assigned, so its callback always sees it.
	c.timer = time.AfterFunc(time.Duration(math.MaxInt64), func() { _ = c.Close() })
	c.timer.Reset(timeout)
	return c
}

func (c *idleConn) Read(b []byte) (int, error) {
	n, err := c.Conn.Read(b)
	if n > 0 {
		c.timer.Reset(c.timeout)
	}
	return n, err
}

func (c *idleConn) Write(b []byte) (int, error) {
	c.timer.Reset(c.timeout)
	n, err := c.Conn.Write(b)
	if n > 0 {
		c.timer.Reset(c.timeout)
	}
	return n, err
}

func (c *idleConn) Close() error {
	c.once.Do(func() {
		c.timer.Stop()
		c.closed()
	})
	return c.Conn.Close()
}

// closeWrite ends the write side only when the connection supports half-close, and closes it otherwise.
func (c *idleConn) closeWrite() {
	if half, ok := c.Conn.(interface{ CloseWrite() error }); ok {
		_ = half.CloseWrite()
		return
	}
	_ = c.Close()
}

// track wraps conn with the idle timeout and registers it so Close can end it. It closes conn and reports
// false when the proxy is already closed.
func (p *Proxy) track(conn net.Conn) (*idleConn, bool) {
	p.mu.Lock()
	defer p.mu.Unlock()
	if p.closed {
		_ = conn.Close()
		return nil, false
	}
	var tracked *idleConn
	tracked = newIdleConn(conn, p.idleTimeout, func() {
		p.mu.Lock()
		delete(p.open, tracked)
		p.mu.Unlock()
	})
	p.open[tracked] = struct{}{}
	return tracked, true
}
