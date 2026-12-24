package runtimeplatform

import (
	"context"
	"errors"
	"strings"
	"testing"

	"github.com/haandol/milo/server/internal/domain"
)

const (
	discoveryRegion = "ap-northeast-1"
	discoveredARN   = "arn:aws:bedrock-agentcore:" + discoveryRegion + ":123456789012:runtime/milo_code-AbC123xyZ0"
	runtimeRecord   = "/milo/runtime/code-arn"
)

func env(values map[string]string) func(string) string {
	return func(key string) string { return values[key] }
}

type reads struct{ names []string }

func (r *reads) answer(value string, found bool, err error) RecordReader {
	return func(_ context.Context, name string) (string, bool, error) {
		r.names = append(r.names, name)
		return value, found, err
	}
}

func TestDiscoveryUsesTheDeploymentARNDirectlyWithoutReadingAnyRecord(t *testing.T) {
	read := &reads{}
	arn, err := CodeRuntimeARN(context.Background(), env(map[string]string{"MILO_RUNTIME_ARN": discoveredARN}), discoveryRegion,
		read.answer(discoveredARN, true, nil))
	if err != nil || arn != discoveredARN || len(read.names) != 0 {
		t.Fatalf("arn = %q, %v, reads = %v", arn, err, read.names)
	}
}

func TestDiscoveryReadsTheNamedRecordOnceWhenOnlyTheRecordIsConfigured(t *testing.T) {
	read := &reads{}
	arn, err := CodeRuntimeARN(context.Background(), env(map[string]string{"MILO_RUNTIME_ARN_PARAMETER": runtimeRecord}),
		discoveryRegion, read.answer(discoveredARN, true, nil))
	if err != nil || arn != discoveredARN || len(read.names) != 1 || read.names[0] != runtimeRecord {
		t.Fatalf("arn = %q, %v, reads = %v", arn, err, read.names)
	}
}

func TestDiscoveryIsNotReadyWithoutExactlyOneSourceInTheRegion(t *testing.T) {
	for name, values := range map[string]map[string]string{
		"no source":                      {},
		"both sources":                   {"MILO_RUNTIME_ARN": discoveredARN, "MILO_RUNTIME_ARN_PARAMETER": runtimeRecord},
		"a relative record name":         {"MILO_RUNTIME_ARN_PARAMETER": "milo/runtime/code-arn"},
		"a direct ARN in another Region": {"MILO_RUNTIME_ARN": strings.Replace(discoveredARN, discoveryRegion, "us-east-1", 1)},
		"a direct non-runtime ARN":       {"MILO_RUNTIME_ARN": "arn:aws:lambda:" + discoveryRegion + ":123456789012:function:x"},
	} {
		t.Run(name, func(t *testing.T) {
			read := &reads{}
			_, err := CodeRuntimeARN(context.Background(), env(values), discoveryRegion, read.answer(discoveredARN, true, nil))
			if domain.Safe(err).Code != domain.NotReady {
				t.Fatalf("err = %v, want not_ready", err)
			}
		})
	}
}

func TestDiscoveryIsNotReadyWhenTheRecordHoldsNoRuntimeOfTheRegion(t *testing.T) {
	cases := map[string]RecordReader{
		"a missing value":                  (&reads{}).answer("", false, nil),
		"an empty value":                   (&reads{}).answer("", true, nil),
		"a runtime in another Region":      (&reads{}).answer(strings.Replace(discoveredARN, discoveryRegion, "us-east-1", 1), true, nil),
		"an endpoint instead of a runtime": (&reads{}).answer(discoveredARN+"/runtime-endpoint/DEFAULT", true, nil),
		"a failed read, without surfacing the provider error": (&reads{}).answer("", false,
			errors.New("AccessDeniedException: secret provider detail")),
	}
	for name, read := range cases {
		t.Run(name, func(t *testing.T) {
			_, err := CodeRuntimeARN(context.Background(), env(map[string]string{"MILO_RUNTIME_ARN_PARAMETER": runtimeRecord}),
				discoveryRegion, read)
			if domain.Safe(err).Code != domain.NotReady {
				t.Fatalf("err = %v, want not_ready", err)
			}
			if strings.Contains(err.Error(), "secret provider detail") {
				t.Fatalf("err carries the provider text: %v", err)
			}
		})
	}
}

func lookup(values map[string]string) func(string) (string, bool) {
	return func(key string) (string, bool) {
		value, ok := values[key]
		return value, ok
	}
}

func TestRecordedSettingIsTheValueTheRecordOrTheFallback(t *testing.T) {
	const record = "/milo/console/public-url"
	read := &reads{}
	direct, err := Recorded(context.Background(), lookup(map[string]string{"MILO_PUBLIC_URL": "https://direct.example"}),
		"MILO_PUBLIC_URL", "http://fallback", read.answer("https://recorded.example", true, nil))
	if err != nil || direct != "https://direct.example" || len(read.names) != 0 {
		t.Fatalf("direct = %q, %v, reads = %v", direct, err, read.names)
	}
	recorded, err := Recorded(context.Background(), lookup(map[string]string{"MILO_PUBLIC_URL_PARAMETER": record}),
		"MILO_PUBLIC_URL", "http://fallback", read.answer("https://recorded.example", true, nil))
	if err != nil || recorded != "https://recorded.example" || len(read.names) != 1 || read.names[0] != record {
		t.Fatalf("recorded = %q, %v, reads = %v", recorded, err, read.names)
	}
	fallback, err := Recorded(context.Background(), lookup(map[string]string{}), "MILO_PUBLIC_URL", "http://fallback",
		read.answer("", false, nil))
	if err != nil || fallback != "http://fallback" || len(read.names) != 1 {
		t.Fatalf("fallback = %q, %v, reads = %v", fallback, err, read.names)
	}
}

func TestRecordedSettingIsNotReadyWithBothSourcesOrNoRecordedValue(t *testing.T) {
	const record = "/milo/console/client-id"
	cases := map[string]struct {
		values map[string]string
		read   RecordReader
	}{
		"both sources": {map[string]string{"MILO_COGNITO_CLIENT_ID": "client", "MILO_COGNITO_CLIENT_ID_PARAMETER": record},
			(&reads{}).answer("client", true, nil)},
		"a relative record name": {map[string]string{"MILO_COGNITO_CLIENT_ID_PARAMETER": "milo/console/client-id"},
			(&reads{}).answer("client", true, nil)},
		"a missing record": {map[string]string{"MILO_COGNITO_CLIENT_ID_PARAMETER": record}, (&reads{}).answer("", false, nil)},
		"an empty record":  {map[string]string{"MILO_COGNITO_CLIENT_ID_PARAMETER": record}, (&reads{}).answer("", true, nil)},
		"a failed read, without surfacing the provider error": {map[string]string{"MILO_COGNITO_CLIENT_ID_PARAMETER": record},
			(&reads{}).answer("", false, errors.New("AccessDeniedException: secret provider detail"))},
	}
	for name, c := range cases {
		t.Run(name, func(t *testing.T) {
			_, err := Recorded(context.Background(), lookup(c.values), "MILO_COGNITO_CLIENT_ID", "", c.read)
			if domain.Safe(err).Code != domain.NotReady || strings.Contains(err.Error(), "secret provider detail") {
				t.Fatalf("err = %v, want not_ready", err)
			}
		})
	}
}
