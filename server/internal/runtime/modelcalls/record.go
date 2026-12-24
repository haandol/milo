// Package modelcalls records the model calls of one work round as the trusted model gateway forwards them:
// every call's model, token usage, duration and outcome, with the metadata of the request messages it added
// and of its response: each message's role and parts, each part's length, tool names and call ids, the exit
// codes tools report and the files patch-style tool calls change. No message text, tool argument, tool answer
// or reasoning is ever recorded.
package modelcalls

import (
	"encoding/json"
	"errors"
	"fmt"

	contract "github.com/haandol/milo/server/internal/contract/runtime"
	"github.com/haandol/milo/server/internal/domain"
)

// runtimeMaxActiveMS is the runtime's service capacity for one round's active time, in milliseconds.
const runtimeMaxActiveMS = domain.FactoryMaxActiveMinutes * 60 * 1000

const (
	// CallRecordMaxBytes is the most bytes one call's record takes as JSON once it keeps no messages, its
	// model name at full length included.
	CallRecordMaxBytes = 1_536
	// CallsMax is the most calls one round reports: the records of that many, without messages, fill at most
	// half of an output. Messages are what give way within the output's limit; a call never does.
	CallsMax = contract.OutputMaxBytes / 2 / CallRecordMaxBytes
	// CallMessagesMax is the most messages a call keeps on each side, the request messages it added and its
	// response; it keeps the latest.
	CallMessagesMax = 16
	// MessagePartsMax is the most parts a recorded message keeps.
	MessagePartsMax = 16
	// ChangedFilesMax is the most files a patch-style tool call lists; the others are only counted.
	ChangedFilesMax = 64
	// PathMax is the longest path, in UTF-16 code units, a changed file is listed with. A longer one is only
	// counted, never cut, so no fragment of a secret the control service redacts can survive a cut.
	PathMax = 1_000
)

// Role is a recorded message's OpenTelemetry GenAI role, one of the contract's modelMessage roles.
type Role string

// The roles a recorded message has.
const (
	System    Role = "system"
	User      Role = "user"
	Assistant Role = "assistant"
	Tool      Role = "tool"
)

// PartType is the kind of a recorded message part, one of the contract's modelMessage part types.
type PartType string

// The parts a recorded message has; reasoning is never one of them.
const (
	TextPart             PartType = "text"
	ToolCallPart         PartType = "tool_call"
	ToolCallResponsePart PartType = "tool_call_response"
)

// Change is how a patch changes a file.
type Change string

// The changes a patch makes to a file.
const (
	Added   Change = "add"
	Updated Change = "update"
	Deleted Change = "delete"
)

// File is a file a patch-style tool call changes: its path, how, the path an update moves it to, and the lines
// the patch adds and removes.
type File struct {
	Path    string  `json:"path"`
	Change  Change  `json:"change"`
	MovedTo *string `json:"movedTo,omitempty"`
	Added   int64   `json:"added"`
	Removed int64   `json:"removed"`
}

// Part is the metadata of one part of a recorded message: a text, a tool call or a tool's answer. Lengths are
// counted in UTF-16 code units, as the contract's other implementations count them.
type Part struct {
	Type PartType
	// Length is the characters of the part's text, the call's arguments or the tool's answer.
	Length int64
	// ID is a tool call's or tool answer's call identifier; nil when the provider gave none.
	ID *string
	// Name is a tool call's tool.
	Name string
	// Files are the files a patch-style tool call changes; none when it is no patch or cannot be read.
	Files []File
	// OmittedFiles counts the files it changes beyond Files.
	OmittedFiles int64
	// ExitCode is the exit code a tool's answer reports; nil when it reports none.
	ExitCode *int64
}

// MarshalJSON writes the part in the contract's shape for its type, with only the fields that type has.
func (p Part) MarshalJSON() ([]byte, error) {
	switch p.Type {
	case TextPart:
		return json.Marshal(struct {
			Type   PartType `json:"type"`
			Length int64    `json:"length"`
		}{p.Type, p.Length})
	case ToolCallPart:
		return json.Marshal(struct {
			Type         PartType `json:"type"`
			ID           *string  `json:"id"`
			Name         string   `json:"name"`
			Length       int64    `json:"length"`
			Files        []File   `json:"files,omitempty"`
			OmittedFiles int64    `json:"omittedFiles,omitempty"`
		}{p.Type, p.ID, p.Name, p.Length, p.Files, p.OmittedFiles})
	case ToolCallResponsePart:
		return json.Marshal(struct {
			Type     PartType `json:"type"`
			ID       *string  `json:"id"`
			Length   int64    `json:"length"`
			ExitCode *int64   `json:"exitCode,omitempty"`
		}{p.Type, p.ID, p.Length, p.ExitCode})
	}
	return nil, fmt.Errorf("model message part type %q is not recorded", p.Type)
}

// Message is one recorded message with the OpenTelemetry GenAI roles and parts.
type Message struct {
	Role  Role   `json:"role"`
	Parts []Part `json:"parts"`
}

// Earlier names the earlier call of the round whose conversation holds the first messages a request repeated.
type Earlier struct {
	Call     int64 `json:"call"`
	Messages int64 `json:"messages"`
}

// Call is the record of one model call, in the contract's modelCall shape.
type Call struct {
	Model        string    `json:"model"`
	StartedAt    int64     `json:"startedAt"`
	DurationMS   int64     `json:"durationMs"`
	InputTokens  *int64    `json:"inputTokens"`
	OutputTokens *int64    `json:"outputTokens"`
	Input        []Message `json:"input"`
	Output       []Message `json:"output"`
	Failed       bool      `json:"failed"`
	// MessagesOmitted marks a call whose messages were left out to keep the round within its output.
	MessagesOmitted bool `json:"messagesOmitted,omitempty"`
	// Earlier is set when the request began with an earlier call's conversation.
	Earlier *Earlier `json:"earlier,omitempty"`
	// Dropped counts the messages beyond CallMessagesMax a side left out, its oldest; zero when none.
	Dropped int64 `json:"dropped,omitempty"`
}

// MarshalJSON writes the call with empty message lists as empty arrays, as the contract requires.
func (c Call) MarshalJSON() ([]byte, error) {
	type plain Call
	if c.Input == nil {
		c.Input = []Message{}
	}
	if c.Output == nil {
		c.Output = []Message{}
	}
	return json.Marshal(plain(c))
}

// WithoutMessages is the call's record without its messages, marked so; a call that recorded no message stays
// as it is.
func WithoutMessages(call Call) Call {
	if call.MessagesOmitted || (len(call.Input) == 0 && len(call.Output) == 0) {
		return call
	}
	call.Input, call.Output, call.MessagesOmitted = []Message{}, []Message{}, true
	return call
}

// ErrInvalid reports model-call records the runtime contract does not accept.
var ErrInvalid = errors.New("model calls are not valid")

// Validate checks a round's model calls against the runtime contract's modelCalls document and the rules it
// states only in code: a call marked without messages carries none, and a call's earlier messages are in a
// call before it.
func Validate(calls []Call) error {
	for index, call := range calls {
		if call.MessagesOmitted && (len(call.Input) > 0 || len(call.Output) > 0) {
			return fmt.Errorf("%w: call %d is marked without messages but carries some", ErrInvalid, index)
		}
		if call.Earlier != nil && call.Earlier.Call >= int64(index) {
			return fmt.Errorf("%w: call %d names an earlier call that is not before it", ErrInvalid, index)
		}
	}
	if calls == nil {
		calls = []Call{}
	}
	raw, err := json.Marshal(calls)
	if err != nil {
		return fmt.Errorf("%w: %w", ErrInvalid, err)
	}
	if err := contract.Validate("modelCalls", raw); err != nil {
		return fmt.Errorf("%w: %w", ErrInvalid, err)
	}
	return nil
}
