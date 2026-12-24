package worker

import (
	"bufio"
	"encoding/json"
	"errors"
	"io"
	"sync"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
)

// maxLineBytes bounds one message from the task: a launch carries at most the input document, with room for
// its envelope. A longer line is skipped.
const maxLineBytes = contract.InputMaxBytes + 1<<20

// channel is the worker's end of its channel to the task: one JSON document per line in each direction.
// Sends are queued and written in order without blocking the sender, as Node's process.send does; it is safe
// for concurrent use.
type channel struct {
	conn io.ReadWriteCloser

	mu        sync.Mutex
	connected bool
	queue     []outgoing
	wake      chan struct{}
	stopped   chan struct{}
	once      sync.Once
}

// outgoing is a queued message and what is closed once it was written or can no longer be.
type outgoing struct {
	data []byte
	done chan struct{}
}

func newChannel(conn io.ReadWriteCloser) *channel {
	c := &channel{conn: conn, connected: true, wake: make(chan struct{}, 1), stopped: make(chan struct{})}
	go c.write()
	return c
}

// send queues message; the returned channel closes once it was written, or at once when the channel is
// disconnected.
func (c *channel) send(message any) <-chan struct{} {
	done := make(chan struct{})
	data, err := json.Marshal(message)
	c.mu.Lock()
	if err != nil || !c.connected {
		c.mu.Unlock()
		close(done)
		return done
	}
	c.queue = append(c.queue, outgoing{data: append(data, '\n'), done: done})
	c.mu.Unlock()
	select {
	case c.wake <- struct{}{}:
	default:
	}
	return done
}

func (c *channel) write() {
	for {
		select {
		case <-c.wake:
		case <-c.stopped:
			c.drop()
			return
		}
		for {
			c.mu.Lock()
			if len(c.queue) == 0 || !c.connected {
				c.mu.Unlock()
				break
			}
			next := c.queue[0]
			c.queue = c.queue[1:]
			c.mu.Unlock()
			if _, err := c.conn.Write(next.data); err != nil {
				c.disconnected()
			}
			close(next.done)
		}
		c.drop()
	}
}

// drop releases what can no longer be sent.
func (c *channel) drop() {
	c.mu.Lock()
	defer c.mu.Unlock()
	if c.connected {
		return
	}
	for _, item := range c.queue {
		close(item.done)
	}
	c.queue = nil
}

// disconnected records that nothing reaches the task any more.
func (c *channel) disconnected() {
	c.mu.Lock()
	c.connected = false
	c.mu.Unlock()
}

// read calls handle with each line the task sends, in order, until the channel ends.
func (c *channel) read(handle func(line []byte)) {
	reader := bufio.NewReaderSize(c.conn, 64*1024)
	for {
		line, err := readLine(reader)
		if err != nil {
			c.disconnected()
			return
		}
		if line != nil {
			handle(line)
		}
	}
}

// readLine reads one line without its newline; a line past maxLineBytes is skipped and answered as nil.
func readLine(reader *bufio.Reader) ([]byte, error) {
	var line []byte
	overflow := false
	for {
		chunk, err := reader.ReadSlice('\n')
		if !overflow {
			if len(line)+len(chunk) > maxLineBytes+1 {
				overflow, line = true, nil
			} else {
				line = append(line, chunk...)
			}
		}
		if errors.Is(err, bufio.ErrBufferFull) {
			continue
		}
		if err != nil {
			return nil, err
		}
		if overflow {
			return nil, nil
		}
		return line[:len(line)-1], nil
	}
}

// close disconnects the channel; nothing queued is sent after it.
func (c *channel) close() {
	c.once.Do(func() {
		c.disconnected()
		close(c.stopped)
		c.conn.Close()
	})
}
