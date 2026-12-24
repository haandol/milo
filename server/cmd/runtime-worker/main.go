// Command runtime-worker is the runtime worker the runtime task starts for each round, probe and cached
// workspace removal. It talks to the task only over the channel it inherits (the descriptor NODE_CHANNEL_FD
// names, task.ChannelFD when unset), takes no arguments and reads nothing else from its environment. The
// first SIGTERM or SIGINT stops the work as a cancel order does; a second one ends the worker at once.
package main

import (
	"context"
	"net"
	"os"
	"os/signal"
	"strconv"
	"syscall"

	"github.com/haandol/milo/server/internal/runtime/task"
	"github.com/haandol/milo/server/internal/runtime/worker"
)

func main() {
	fd := task.ChannelFD
	if value, ok := os.LookupEnv(task.ChannelVariable); ok {
		parsed, err := strconv.Atoi(value)
		if err != nil || parsed < 0 {
			os.Exit(1)
		}
		fd = parsed
	}
	file := os.NewFile(uintptr(fd), "runtime-worker-channel")
	if file == nil {
		os.Exit(1)
	}
	conn, err := net.FileConn(file)
	file.Close()
	if err != nil {
		os.Exit(1)
	}
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	for _, sig := range []os.Signal{syscall.SIGTERM, syscall.SIGINT} {
		signals := make(chan os.Signal, 1)
		signal.Notify(signals, sig)
		go func() {
			<-signals
			// Only the first of each signal is the worker's; the next one has its default effect.
			signal.Reset(sig)
			cancel()
		}()
	}
	worker.Serve(ctx, conn, worker.Options{})
}
