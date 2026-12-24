// Package tz reads time zones from one database wherever the server runs: the pinned Go toolchain's zone
// database, embedded here. The standard library reads the host's zone files before any embedded data, so the
// same code would answer differently on a developer machine, in Lambda and in the runtime image; every zone the
// server uses comes from Load instead. The names it takes are the ones the TypeScript server's Intl (ICU) takes,
// in any ASCII letter case, each read as the zone ICU reads for it (zones.json, which testdata/generate.ts writes).
package tz

import (
	"archive/zip"
	"bytes"
	_ "embed"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"sync"
	"time"
)

//go:embed zoneinfo.zip
var database []byte

// zones.json pairs every name ICU takes with the zone ICU reads for it.
//
//go:embed zones.json
var names []byte

var (
	openOnce sync.Once
	files    map[string]*zip.File
	accepted map[string]string
	openErr  error
	loaded   sync.Map
)

// ErrUnknownZone is a name the zone database does not hold.
var ErrUnknownZone = errors.New("unknown time zone")

// Valid reports whether a zone name is one Load reads.
func Valid(name string) bool {
	if open() != nil {
		return false
	}
	_, ok := accepted[asciiLower(name)]
	return ok
}

// Load answers the named zone, read once: a name ICU takes, in any ASCII letter case, read from the database
// under its own name when the database holds it and otherwise as the zone ICU reads for it. Every other name is
// refused, the host's "Local" and the empty name included.
func Load(name string) (*time.Location, error) {
	if cached, ok := loaded.Load(name); ok {
		return cached.(*time.Location), nil
	}
	if err := open(); err != nil {
		return nil, err
	}
	canonical, ok := accepted[asciiLower(name)]
	if !ok {
		return nil, fmt.Errorf("%w: %q", ErrUnknownZone, name)
	}
	if canonical == "UTC" {
		return time.UTC, nil
	}
	read := canonical
	if spelled := spelling(name); files[spelled] != nil {
		read = spelled
	}
	location, err := zone(read)
	if err != nil {
		return nil, err
	}
	actual, _ := loaded.LoadOrStore(name, location)
	return actual.(*time.Location), nil
}

// spelling is the database's own spelling of a name ICU takes in another letter case, or the name.
func spelling(name string) string {
	if files[name] != nil {
		return name
	}
	for candidate := range files {
		if asciiLower(candidate) == asciiLower(name) {
			return candidate
		}
	}
	return name
}

func open() error {
	openOnce.Do(func() {
		reader, err := zip.NewReader(bytes.NewReader(database), int64(len(database)))
		if err != nil {
			openErr = fmt.Errorf("open the zone database: %w", err)
			return
		}
		files = make(map[string]*zip.File, len(reader.File))
		for _, file := range reader.File {
			files[file.Name] = file
		}
		var pairs [][2]string
		if err := json.Unmarshal(names, &pairs); err != nil {
			openErr = fmt.Errorf("read the zone names: %w", err)
			return
		}
		accepted = make(map[string]string, len(pairs))
		for _, pair := range pairs {
			accepted[asciiLower(pair[0])] = pair[1]
		}
	})
	return openErr
}

// zone reads one zone of the database.
func zone(name string) (*time.Location, error) {
	file, ok := files[name]
	if !ok {
		return nil, fmt.Errorf("%w: %q", ErrUnknownZone, name)
	}
	opened, err := file.Open()
	if err != nil {
		return nil, err
	}
	defer opened.Close()
	data, err := io.ReadAll(opened)
	if err != nil {
		return nil, err
	}
	location, err := time.LoadLocationFromTZData(name, data)
	if err != nil {
		return nil, fmt.Errorf("%w: %q", ErrUnknownZone, name)
	}
	return location, nil
}

func asciiLower(s string) string {
	b := []byte(s)
	for i, c := range b {
		if c >= 'A' && c <= 'Z' {
			b[i] = c + 'a' - 'A'
		}
	}
	return string(b)
}
