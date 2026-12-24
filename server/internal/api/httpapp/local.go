package httpapp

import (
	"io"
	"net/http"
	"net/http/httputil"
	"net/url"
	"strconv"
	"strings"
)

// Node.js keeps only the first of these repeated request headers.
var firstOnly = map[string]bool{
	"age": true, "authorization": true, "content-length": true, "content-type": true, "etag": true,
	"expires": true, "from": true, "host": true, "if-modified-since": true, "if-unmodified-since": true,
	"last-modified": true, "location": true, "max-forwards": true, "proxy-authorization": true, "referer": true,
	"retry-after": true, "server": true, "user-agent": true,
}

// nodeHeaders joins request headers as a Node.js HTTP server does.
func nodeHeaders(r *http.Request) map[string]string {
	headers := map[string]string{}
	for name, values := range r.Header {
		key := strings.ToLower(name)
		switch {
		case firstOnly[key]:
			headers[key] = values[0]
		case key == "cookie":
			headers[key] = strings.Join(values, "; ")
		default:
			headers[key] = strings.Join(values, ", ")
		}
	}
	if r.Host != "" {
		headers["host"] = r.Host
	}
	if r.ContentLength > 0 && headers["content-length"] == "" {
		headers["content-length"] = strconv.FormatInt(r.ContentLength, 10)
	}
	if len(r.TransferEncoding) > 0 {
		headers["transfer-encoding"] = strings.Join(r.TransferEncoding, ", ")
	}
	return headers
}

// LocalHandler serves the app over HTTP for local development, where no gateway stands in front: a request
// the app has no route for goes to fallback when one is given.
func LocalHandler(app *App, fallback *url.URL) http.Handler {
	var proxy *httputil.ReverseProxy
	if fallback != nil {
		proxy = &httputil.ReverseProxy{Rewrite: func(out *httputil.ProxyRequest) {
			out.SetURL(fallback)
			out.Out.Host = out.In.Host
		}}
	}
	return http.HandlerFunc(func(rw http.ResponseWriter, r *http.Request) {
		target := r.RequestURI
		if r.URL.IsAbs() || !strings.HasPrefix(target, "/") {
			target = r.URL.RequestURI()
		}
		path, _, _ := strings.Cut(target, "?")
		if proxy != nil && !app.Serves(r.Method, path) {
			proxy.ServeHTTP(rw, r)
			return
		}
		body, err := io.ReadAll(io.LimitReader(r.Body, BodyLimit+1))
		if err != nil {
			http.Error(rw, "", http.StatusBadRequest)
			return
		}
		result := app.Serve(r.Context(), &Request{Method: r.Method, URL: target, Header: nodeHeaders(r), Body: body})
		header := rw.Header()
		for _, h := range result.Headers {
			header[http.CanonicalHeaderKey(h.Name)] = []string{h.Value}
		}
		for _, cookie := range result.Cookies {
			header.Add("Set-Cookie", cookie)
		}
		header.Set("Content-Length", strconv.Itoa(len(result.Body)))
		rw.WriteHeader(result.Status)
		if r.Method != http.MethodHead {
			_, _ = rw.Write(result.Body)
		}
	})
}
