// Package awssdk holds what every AWS SDK client of the server is configured with. The SDK closes a request
// body as soon as the answer's headers arrive, while net/http may still be checking the body for bytes past
// its length; a closed SDK body answers that check's WriteTo with io.EOF, which net/http takes as a failed write
// and closes the connection, cutting off the answer being read (a read then looks like an unavailable provider,
// a write like an unknown outcome). SendByRead sends each body only through Read, which ends cleanly instead.
// smithy-go releases from 2026-12-17 on also end the closed body cleanly; the option keeps that independent of the
// SDK's release.
package awssdk

import (
	"context"
	"io"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/smithy-go/middleware"
	smithyhttp "github.com/aws/smithy-go/transport/http"
)

// With returns cfg with SendByRead added, so every client made from it sends request bodies only through Read.
func With(cfg aws.Config) aws.Config {
	cfg.APIOptions = append(append([]func(*middleware.Stack) error{}, cfg.APIOptions...), SendByRead)
	return cfg
}

// SendByRead is the API option that hides every method of a request body but Read. It runs last, after
// signing has hashed and rewound the body; a streamed (pipe) body is left alone.
func SendByRead(stack *middleware.Stack) error {
	return stack.Finalize.Add(middleware.FinalizeMiddlewareFunc("SendBodyByRead",
		func(ctx context.Context, in middleware.FinalizeInput, next middleware.FinalizeHandler) (middleware.FinalizeOutput, middleware.Metadata, error) {
			if req, ok := in.Request.(*smithyhttp.Request); ok && req.GetStream() != nil {
				if _, pipe := req.GetStream().(*io.PipeReader); !pipe {
					sent, err := req.SetStream(onlyRead{req.GetStream()})
					if err != nil {
						return middleware.FinalizeOutput{}, middleware.Metadata{}, err
					}
					in.Request = sent
				}
			}
			return next.HandleFinalize(ctx, in)
		}), middleware.After)
}

// onlyRead hides every method of a reader but Read.
type onlyRead struct{ io.Reader }
