// Command local-console is the local installation's address, where the API runs in a container that joins this
// one's network namespace: `local-console serve --listen <address> --web <directory> --api <API URL>` serves the
// user's own screen, the files the directory holds, and sends /health, /api and every path under /api/ to the API
// (httpapp.ConsoleHandler), with the request's Host, so the browser reaches both on one origin as it does through
// the deployment's distribution. Milo ships no screen: while the directory is empty only the API answers. The API
// must be on this host's loopback: it runs in this command's network namespace and listens on its loopback, so
// this listener is the only way to it. The listener is open to every network the container is on, the Code
// Runtime's included, so the API's own authentication, not the network, is what guards it. It is a development
// helper, not a product entry point; its log holds addresses only.
package main

import (
	"context"
	"errors"
	"flag"
	"fmt"
	"io"
	"log/slog"
	"net"
	"net/http"
	"net/http/httputil"
	"net/url"
	"os"
	"os/signal"
	"syscall"
	"time"

	"github.com/haandol/milo/server/internal/api/httpapp"
	"github.com/haandol/milo/server/internal/logging"
)

const usage = "usage: local-console serve --web <directory> [--listen <address>] [--api <loopback URL>]"

// settings are what serve was asked to serve.
type settings struct {
	listen string
	web    string
	api    *url.URL
}

// parse reads serve's arguments; an API that is not a plain http URL on loopback is refused.
func parse(args []string) (settings, error) {
	if len(args) == 0 || args[0] != "serve" {
		return settings{}, errors.New(usage)
	}
	flags := flag.NewFlagSet("serve", flag.ContinueOnError)
	flags.SetOutput(io.Discard)
	listen := flags.String("listen", "127.0.0.1:4311", "address to serve on")
	web := flags.String("web", "", "directory of the built screen")
	api := flags.String("api", "http://127.0.0.1:4310", "the API's loopback URL")
	if err := flags.Parse(args[1:]); err != nil || flags.NArg() > 0 || *web == "" {
		return settings{}, errors.New(usage)
	}
	if _, _, err := net.SplitHostPort(*listen); err != nil {
		return settings{}, errors.New("the listen address is no host and port")
	}
	target, err := loopbackAPI(*api)
	if err != nil {
		return settings{}, err
	}
	return settings{listen: *listen, web: *web, api: target}, nil
}

// loopbackAPI is the API's URL when it is a plain http origin on loopback.
func loopbackAPI(value string) (*url.URL, error) {
	target, err := url.Parse(value)
	if err != nil || target.Scheme != "http" || target.User != nil || target.RawQuery != "" || target.Fragment != "" ||
		(target.Path != "" && target.Path != "/") {
		return nil, errors.New("the API is no plain http origin")
	}
	host := target.Hostname()
	if ip := net.ParseIP(host); host != "localhost" && (ip == nil || !ip.IsLoopback()) {
		return nil, errors.New("the API must be on loopback")
	}
	target.Path = ""
	return target, nil
}

// handler serves the screen and sends the API's paths to api with the request's Host.
func handler(s settings, log *slog.Logger) http.Handler {
	proxy := &httputil.ReverseProxy{
		Rewrite: func(out *httputil.ProxyRequest) {
			out.SetURL(s.api)
			out.Out.Host = out.In.Host
		},
		// The cause stays out of the log; the API's own log says why it did not answer.
		ErrorHandler: func(w http.ResponseWriter, _ *http.Request, _ error) {
			log.Warn("milo_console_api_unavailable")
			w.WriteHeader(http.StatusBadGateway)
		},
	}
	return httpapp.ConsoleHandler(proxy, s.web)
}

func run(ctx context.Context, args []string, log *slog.Logger) error {
	s, err := parse(args)
	if err != nil {
		return err
	}
	server := &http.Server{Addr: s.listen, Handler: handler(s, log), ReadHeaderTimeout: 10 * time.Second}
	go func() {
		<-ctx.Done()
		shutdown, cancel := context.WithTimeout(context.Background(), 5*time.Second)
		defer cancel()
		_ = server.Shutdown(shutdown)
	}()
	log.Info("milo_console_listening", "address", s.listen, "api", s.api.Host)
	if err := server.ListenAndServe(); !errors.Is(err, http.ErrServerClosed) {
		return err
	}
	return nil
}

func main() {
	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()
	if err := run(ctx, os.Args[1:], logging.New(os.Stderr, os.LookupEnv)); err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}
