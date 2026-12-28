// Package deploystep holds the steps a deployment runs as CloudFormation custom resources: the first operator, the
// installation agent, the retention of the Code Runtime's logs and the Region's shared observability. Each runs in a
// function of its own, with only that step's permissions, from the one deploy-step executable.
//
// A step answers CloudFormation its outcome and nothing else: of a failure only its name, so provider messages,
// which may name resources or people, never reach the stack's events.
package deploystep

import (
	"context"
	"errors"
	"fmt"
	"time"

	"github.com/aws/aws-lambda-go/cfn"
	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/smithy-go"
)

// Data are the values a step's resource offers the stack.
type Data map[string]string

// Properties are the properties the stack gives a step's resource, which CloudFormation sends as text.
type Properties map[string]string

// Step is one deployment step.
type Step struct {
	// Title opens the reason of a failure.
	Title string
	// ID names the resource when CloudFormation has not named it yet.
	ID func(cfn.Event, Properties) string
	// Ensure brings the installation to what the properties describe; it runs again on every change of them.
	Ensure func(context.Context, Properties) (Data, error)
	// Remove undoes the step when its resource is deleted; nil keeps everything the step made.
	Remove func(context.Context, Properties) error
}

// Steps are the steps by the name the function's MILO_DEPLOY_STEP gives.
func Steps(cfg aws.Config) map[string]Step {
	return map[string]Step{
		"runtime-logs":         runtimeLogsStep(cfg),
		"operator-bootstrap":   operatorStep(cfg),
		"installation-agent":   agentStep(cfg),
		"shared-observability": observabilityStep(cfg),
	}
}

// Handler runs a step for each event of its resource and answers CloudFormation. CloudFormation takes an answer
// whose physical id differs from the one it knows as a replacement, so a known id is always kept.
func (s Step) Handler() cfn.CustomResourceFunction {
	return func(ctx context.Context, event cfn.Event) (string, map[string]any, error) {
		properties := Properties{}
		for name, value := range event.ResourceProperties {
			properties[name] = fmt.Sprint(value)
		}
		id := event.PhysicalResourceID
		if id == "" {
			id = s.ID(event, properties)
		}
		var data Data
		var err error
		switch {
		case event.RequestType != cfn.RequestDelete:
			data, err = s.Ensure(ctx, properties)
		case s.Remove != nil:
			err = s.Remove(ctx, properties)
		}
		if err != nil {
			return id, nil, fmt.Errorf("%s failed: %s", s.Title, name(err))
		}
		answer := map[string]any{}
		for key, value := range data {
			answer[key] = value
		}
		return id, answer, nil
	}
}

// failure is a step's own failure, known by its name alone.
type failure string

func (f failure) Error() string { return string(f) }

// name is what of a failure may leave the function: a step's own name for it or the AWS error code.
func name(err error) string {
	var own failure
	if errors.As(err, &own) {
		return string(own)
	}
	var api smithy.APIError
	if errors.As(err, &api) {
		return api.ErrorCode()
	}
	return "Error"
}

// wait sleeps for the duration, or until the context ends.
func wait(ctx context.Context, duration time.Duration) error {
	timer := time.NewTimer(duration)
	defer timer.Stop()
	select {
	case <-ctx.Done():
		return ctx.Err()
	case <-timer.C:
		return nil
	}
}
