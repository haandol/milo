package runtimeplatform

import (
	"context"
	"errors"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/sfn"
	sfntypes "github.com/aws/aws-sdk-go-v2/service/sfn/types"
	"github.com/aws/smithy-go"

	"github.com/haandol/milo/server/internal/api/platform/ports"
	"github.com/haandol/milo/server/internal/jsjson"
)

// conductorPages is how many pages of running conductors one pass reads; more than that cannot be established
// now.
const conductorPages = 20

// conductorCallTimeout bounds every Step Functions call.
const conductorCallTimeout = 10 * time.Second

// StepFunctionsAPI is the part of the Step Functions client the conductors use: a client made from
// awssdk.With(cfg), so its request bodies are sent only through Read.
type StepFunctionsAPI interface {
	StartExecution(ctx context.Context, input *sfn.StartExecutionInput, optFns ...func(*sfn.Options)) (*sfn.StartExecutionOutput, error)
	ListExecutions(ctx context.Context, input *sfn.ListExecutionsInput, optFns ...func(*sfn.Options)) (*sfn.ListExecutionsOutput, error)
}

// StepFunctionsConductors are conductors as executions of one Step Functions Standard state machine, each named
// by its conductor's identity: starting a name again starts nothing new, and the running names are the live
// conductors.
type StepFunctionsConductors struct {
	client          StepFunctionsAPI
	stateMachineARN string
}

var _ ports.ConductorPort = (*StepFunctionsConductors)(nil)

// NewStepFunctionsConductors returns the conductors of the state machine.
func NewStepFunctionsConductors(client StepFunctionsAPI, stateMachineARN string) *StepFunctionsConductors {
	return &StepFunctionsConductors{client: client, stateMachineARN: stateMachineARN}
}

// Start starts the execution named conductor with the run and conductor as its only input. An execution of that
// name that exists already, running or ended, is the conductor started before: that is not a failure. Any other
// failure is returned as the client answered it.
func (c *StepFunctionsConductors) Start(ctx context.Context, runID, conductor string) error {
	ctx, cancel := context.WithTimeout(ctx, conductorCallTimeout)
	defer cancel()
	// The same conductor always gets the same input, so a repeated start is recognised as the same one.
	input := jsjson.MustStringify(jsjson.Obj("runId", runID, "conductor", conductor, "loop", 0))
	_, err := c.client.StartExecution(ctx, &sfn.StartExecutionInput{
		StateMachineArn: aws.String(c.stateMachineARN),
		Name:            aws.String(conductor),
		Input:           aws.String(string(input)),
	})
	var api smithy.APIError
	if err != nil && errors.As(err, &api) && api.ErrorCode() == "ExecutionAlreadyExists" {
		return nil
	}
	return err
}

// Live answers the names of the running executions, read page by page. known is false when they span more pages
// than one pass reads.
func (c *StepFunctionsConductors) Live(ctx context.Context) (map[string]struct{}, bool, error) {
	names := map[string]struct{}{}
	var next *string
	for page := 0; page < conductorPages; page++ {
		answer, err := c.list(ctx, next)
		if err != nil {
			return nil, false, err
		}
		for _, execution := range answer.Executions {
			if execution.Name != nil && *execution.Name != "" {
				names[*execution.Name] = struct{}{}
			}
		}
		next = answer.NextToken
		if next == nil || *next == "" {
			return names, true, nil
		}
	}
	return nil, false, nil
}

func (c *StepFunctionsConductors) list(ctx context.Context, next *string) (*sfn.ListExecutionsOutput, error) {
	ctx, cancel := context.WithTimeout(ctx, conductorCallTimeout)
	defer cancel()
	return c.client.ListExecutions(ctx, &sfn.ListExecutionsInput{
		StateMachineArn: aws.String(c.stateMachineARN),
		StatusFilter:    sfntypes.ExecutionStatusRunning,
		MaxResults:      1000,
		NextToken:       next,
	})
}
