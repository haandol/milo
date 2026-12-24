package runtimeplatform

import (
	"context"
	"encoding/json"
	"errors"
	"strconv"
	"testing"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/sfn"
	sfntypes "github.com/aws/aws-sdk-go-v2/service/sfn/types"
)

const machine = "arn:aws:states:ap-northeast-1:123456789012:stateMachine:milo-conductor"

// stepFunctions records each call and answers from the test's script.
type stepFunctions struct {
	starts    []*sfn.StartExecutionInput
	lists     []*sfn.ListExecutionsInput
	deadlines []bool
	start     func(*sfn.StartExecutionInput) error
	list      func(*sfn.ListExecutionsInput) *sfn.ListExecutionsOutput
}

func (s *stepFunctions) StartExecution(ctx context.Context, input *sfn.StartExecutionInput, _ ...func(*sfn.Options)) (*sfn.StartExecutionOutput, error) {
	_, bounded := ctx.Deadline()
	s.deadlines = append(s.deadlines, bounded)
	s.starts = append(s.starts, input)
	if s.start != nil {
		if err := s.start(input); err != nil {
			return nil, err
		}
	}
	return &sfn.StartExecutionOutput{}, nil
}

func (s *stepFunctions) ListExecutions(ctx context.Context, input *sfn.ListExecutionsInput, _ ...func(*sfn.Options)) (*sfn.ListExecutionsOutput, error) {
	_, bounded := ctx.Deadline()
	s.deadlines = append(s.deadlines, bounded)
	s.lists = append(s.lists, input)
	return s.list(input), nil
}

func TestStartsAConductorAsTheExecutionNamedByItsIdentityWithOnlyTheRunAndConductorAsInput(t *testing.T) {
	client := &stepFunctions{}
	if err := NewStepFunctionsConductors(client, machine).Start(context.Background(), "run-1", "conductor-1"); err != nil {
		t.Fatal(err)
	}
	start := client.starts[0]
	if aws.ToString(start.StateMachineArn) != machine || aws.ToString(start.Name) != "conductor-1" {
		t.Fatalf("start = %+v", start)
	}
	if aws.ToString(start.Input) != `{"runId":"run-1","conductor":"conductor-1","loop":0}` {
		t.Fatalf("input = %s", aws.ToString(start.Input))
	}
	// Every call is bounded in time.
	if !client.deadlines[0] {
		t.Fatal("the start is not bounded in time")
	}
}

func TestStartingAConductorStartedBeforeIsDoneAndAnyOtherFailurePassesOn(t *testing.T) {
	existing := &stepFunctions{start: func(*sfn.StartExecutionInput) error {
		return &sfntypes.ExecutionAlreadyExists{Message: aws.String("Execution already exists")}
	}}
	if err := NewStepFunctionsConductors(existing, machine).Start(context.Background(), "run-1", "conductor-1"); err != nil {
		t.Fatalf("a repeated start failed: %v", err)
	}
	throttled := errors.New("throttled")
	failing := &stepFunctions{start: func(*sfn.StartExecutionInput) error { return throttled }}
	if err := NewStepFunctionsConductors(failing, machine).Start(context.Background(), "run-1", "c"); !errors.Is(err, throttled) {
		t.Fatalf("err = %v, want the client's failure", err)
	}
}

func TestListsRunningConductorsAcrossPagesAndIsUnknownWhenTheyCannotAllBeRead(t *testing.T) {
	pages := &stepFunctions{list: func(input *sfn.ListExecutionsInput) *sfn.ListExecutionsOutput {
		page := 0
		if input.NextToken != nil {
			page, _ = strconv.Atoi(*input.NextToken)
		}
		answer := &sfn.ListExecutionsOutput{Executions: []sfntypes.ExecutionListItem{
			{Name: aws.String("conductor-" + strconv.Itoa(page))}, {},
		}}
		if page < 2 {
			answer.NextToken = aws.String(strconv.Itoa(page + 1))
		}
		return answer
	}}
	live, known, err := NewStepFunctionsConductors(pages, machine).Live(context.Background())
	if err != nil || !known {
		t.Fatalf("live = %v, %v, %v", live, known, err)
	}
	got, _ := json.Marshal(live)
	if len(live) != 3 || string(got) != `{"conductor-0":{},"conductor-1":{},"conductor-2":{}}` {
		t.Fatalf("live = %s", got)
	}
	for i, input := range pages.lists {
		if aws.ToString(input.StateMachineArn) != machine || input.StatusFilter != sfntypes.ExecutionStatusRunning ||
			input.MaxResults != 1000 || !pages.deadlines[i] {
			t.Fatalf("list = %+v", input)
		}
	}
	if pages.lists[0].NextToken != nil {
		t.Fatal("the first page sent a token")
	}
	// More pages than one pass reads: the running conductors cannot be established now.
	endless := &stepFunctions{list: func(*sfn.ListExecutionsInput) *sfn.ListExecutionsOutput {
		return &sfn.ListExecutionsOutput{Executions: []sfntypes.ExecutionListItem{{Name: aws.String("conductor")}}, NextToken: aws.String("more")}
	}}
	live, known, err = NewStepFunctionsConductors(endless, machine).Live(context.Background())
	if err != nil || known || live != nil {
		t.Fatalf("live = %v, %v, %v", live, known, err)
	}
	if len(endless.lists) != 20 {
		t.Fatalf("pages read = %d, want 20", len(endless.lists))
	}
}
