//go:build !linux

package main

import (
	"context"
	"errors"
)

// codeRuntime needs the runtime image: its isolation exists on Linux alone.
func (f *fixture) codeRuntime(context.Context, string, string, *script) (*flowRunner, func(), error) {
	return nil, nil, errors.New("the delivery flow runs in the Code Runtime image")
}
