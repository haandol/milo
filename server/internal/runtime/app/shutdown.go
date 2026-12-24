package app

import (
	"os"
	"os/signal"
	"syscall"
	"time"
)

// emergencyExit is how long a shutdown may take before the process exits with a failure.
const emergencyExit = 30 * time.Second

// CloseOnSignal closes the runtime once on SIGTERM or SIGINT: release stops the runtime's own work, then the
// server drops its connections and stops listening. A shutdown that has not finished within thirty seconds
// exits the process with status 1, and a second signal during the shutdown ends the process as the signal
// does by default. The returned channel is closed once the server closed.
func CloseOnSignal(server *Server, release func()) <-chan struct{} {
	signals := make(chan os.Signal, 1)
	signal.Notify(signals, syscall.SIGTERM, syscall.SIGINT)
	received := make(chan os.Signal, 1)
	go func() {
		received <- <-signals
		// Only the first signal is handled; the next one has its default effect.
		signal.Reset(syscall.SIGTERM, syscall.SIGINT)
	}()
	return closeOn(received, server, release, os.Exit, emergencyExit)
}

// closeOn closes the runtime on the first value of signals, exiting with status 1 through exit when release
// and the close take longer than emergency.
func closeOn(signals <-chan os.Signal, server *Server, release func(), exit func(int), emergency time.Duration) <-chan struct{} {
	closed := make(chan struct{})
	go func() {
		<-signals
		timer := time.AfterFunc(emergency, func() { exit(1) })
		release()
		_ = server.Close()
		timer.Stop()
		close(closed)
	}()
	return closed
}
