package httpapp

import (
	"net/http"
	"os"
	"path/filepath"
	"strings"
)

// ConsoleHandler serves the user's own screen on the same origin as the API: /health, /api and every path under
// /api/ go to api, and any other path is the file under webRoot it names, or webRoot's index.html when it
// names no file there, for a screen may route its own paths. Without a screen in webRoot it is not found. A path
// never names a file outside webRoot.
func ConsoleHandler(api http.Handler, webRoot string) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		path := r.URL.Path
		if path == "/health" || path == "/api" || strings.HasPrefix(path, "/api/") {
			api.ServeHTTP(w, r)
			return
		}
		file := filepath.Join(webRoot, filepath.FromSlash(filepath.Clean("/"+path)))
		if info, err := os.Stat(file); err != nil || info.IsDir() {
			file = filepath.Join(webRoot, "index.html")
		}
		http.ServeFile(w, r, file)
	})
}
