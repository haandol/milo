package runtimeplatform

import (
	"context"
	"regexp"
	"sync"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/ssm"

	"github.com/haandol/milo/server/internal/awssdk"
	"github.com/haandol/milo/server/internal/domain"
)

var (
	recordName = regexp.MustCompile(`^(?:/[A-Za-z0-9_.-]+)+$`)
	runtimeIn  = regexp.MustCompile(`^arn:aws(?:-cn|-us-gov)?:bedrock-agentcore:([a-z0-9-]+):\d{12}:runtime/[A-Za-z0-9_-]+$`)
)

// RecordReader reads a deployment record's value; found is false when the record holds none.
type RecordReader func(ctx context.Context, name string) (value string, found bool, err error)

// CodeRuntimeARN is the Code Runtime ARN the deployment gives the API, from getenv: MILO_RUNTIME_ARN directly,
// or MILO_RUNTIME_ARN_PARAMETER naming the deployment's record of it, which read reads once. The control steps
// read the record when they start, so a release never makes their update wait for the Code Runtime's. Exactly
// one source is configured and the value must name a runtime in region; anything else, a failed read included,
// is not_ready, and the provider's error is never surfaced.
func CodeRuntimeARN(ctx context.Context, getenv func(string) string, region string, read RecordReader) (string, error) {
	direct := getenv("MILO_RUNTIME_ARN")
	record := getenv("MILO_RUNTIME_ARN_PARAMETER")
	if (direct != "") == (record != "") {
		return "", domain.NewError(domain.NotReady)
	}
	arn := direct
	if record != "" {
		if !recordName.MatchString(record) {
			return "", domain.NewError(domain.NotReady)
		}
		value, found, err := read(ctx, record)
		if err != nil || !found {
			return "", domain.NewError(domain.NotReady)
		}
		arn = value
	}
	if match := runtimeIn.FindStringSubmatch(arn); arn == "" || match == nil || match[1] != region {
		return "", domain.NewError(domain.NotReady)
	}
	return arn, nil
}

// Recorded is the setting name the deployment gives, from lookup: name directly, or name_PARAMETER naming the
// deployment's record of it, which read reads once; fallback when neither is set. The API reads a management screen's
// address and sign-in client this way, since its distribution and that client are declared after it. Both
// sources, a record name that is no absolute path, a failed read and an empty record are not_ready, and the
// provider's error is never surfaced.
func Recorded(ctx context.Context, lookup func(string) (string, bool), name, fallback string, read RecordReader) (string, error) {
	direct, hasDirect := lookup(name)
	record, hasRecord := lookup(name + "_PARAMETER")
	switch {
	case !hasRecord:
		if !hasDirect {
			return fallback, nil
		}
		return direct, nil
	case hasDirect || !recordName.MatchString(record):
		return "", domain.NewError(domain.NotReady)
	}
	value, found, err := read(ctx, record)
	if err != nil || !found || value == "" {
		return "", domain.NewError(domain.NotReady)
	}
	return value, nil
}

// ParameterReader reads deployment records from Systems Manager Parameter Store, with a client it makes on the
// first read (three attempts per read; request bodies sent as awssdk.SendByRead does).
func ParameterReader(cfg aws.Config) RecordReader {
	var once sync.Once
	var client *ssm.Client
	return func(ctx context.Context, name string) (string, bool, error) {
		once.Do(func() {
			client = ssm.NewFromConfig(awssdk.With(cfg), func(o *ssm.Options) { o.RetryMaxAttempts = 3 })
		})
		answer, err := client.GetParameter(ctx, &ssm.GetParameterInput{Name: aws.String(name)})
		if err != nil {
			return "", false, err
		}
		if answer.Parameter == nil || answer.Parameter.Value == nil {
			return "", false, nil
		}
		return *answer.Parameter.Value, true, nil
	}
}
