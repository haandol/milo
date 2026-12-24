// Package logging builds the JSON logger the server's Lambda commands write: slog's JSON lines, whose `level`
// field ("DEBUG", "INFO", "WARN", "ERROR") Lambda filters a function configured for JSON logs by.
package logging

import (
	"io"
	"log/slog"
	"strings"
)

// New returns a JSON logger on w at the application log level Lambda passes (Level).
func New(w io.Writer, lookup func(string) (string, bool)) *slog.Logger {
	return slog.New(slog.NewJSONHandler(w, &slog.HandlerOptions{Level: Level(lookup)}))
}

// Level is the minimum level AWS_LAMBDA_LOG_LEVEL names (TRACE, DEBUG, INFO, WARN, ERROR or FATAL, in any
// case), so a line Lambda would drop is not written at all; unset or unknown, INFO. slog has no TRACE or
// FATAL: TRACE admits everything DEBUG does and FATAL nothing slog writes.
func Level(lookup func(string) (string, bool)) slog.Level {
	value, _ := lookup("AWS_LAMBDA_LOG_LEVEL")
	switch strings.ToUpper(strings.TrimSpace(value)) {
	case "TRACE":
		return slog.LevelDebug - 4
	case "DEBUG":
		return slog.LevelDebug
	case "WARN":
		return slog.LevelWarn
	case "ERROR":
		return slog.LevelError
	case "FATAL":
		return slog.LevelError + 4
	}
	return slog.LevelInfo
}
