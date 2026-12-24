package logging

import (
	"bytes"
	"encoding/json"
	"log/slog"
	"strings"
	"testing"
)

func lookup(values map[string]string) func(string) (string, bool) {
	return func(name string) (string, bool) {
		value, ok := values[name]
		return value, ok
	}
}

func TestLevelFollowsLambdasApplicationLevel(t *testing.T) {
	for value, want := range map[string]slog.Level{
		"TRACE": slog.LevelDebug - 4, "debug": slog.LevelDebug, "INFO": slog.LevelInfo, "Warn": slog.LevelWarn,
		"ERROR": slog.LevelError, "FATAL": slog.LevelError + 4, "WARNING": slog.LevelInfo, "": slog.LevelInfo,
	} {
		if got := Level(lookup(map[string]string{"AWS_LAMBDA_LOG_LEVEL": value})); got != want {
			t.Errorf("AWS_LAMBDA_LOG_LEVEL=%q: %v, want %v", value, got, want)
		}
	}
	if got := Level(lookup(nil)); got != slog.LevelInfo {
		t.Errorf("unset: %v, want INFO", got)
	}
}

// Lambda filters JSON lines by their "level" field, spelled DEBUG, INFO, WARN or ERROR; a line below the
// configured level is not written at all.
func TestWritesJSONLinesWithTheLevelsLambdaFiltersOn(t *testing.T) {
	var out bytes.Buffer
	log := New(&out, lookup(map[string]string{"AWS_LAMBDA_LOG_LEVEL": "WARN"}))
	log.Debug("debug")
	log.Info("info")
	log.Warn("warn")
	log.Error("error")
	var levels []string
	for _, line := range strings.Split(strings.TrimSpace(out.String()), "\n") {
		var entry struct {
			Level string `json:"level"`
			Msg   string `json:"msg"`
		}
		if err := json.Unmarshal([]byte(line), &entry); err != nil {
			t.Fatalf("not a JSON line: %q", line)
		}
		levels = append(levels, entry.Level+" "+entry.Msg)
	}
	if strings.Join(levels, ",") != "WARN warn,ERROR error" {
		t.Fatalf("lines %v", levels)
	}
}
