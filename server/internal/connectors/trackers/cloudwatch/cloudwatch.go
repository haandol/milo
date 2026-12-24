// Package cloudwatch is the CloudWatch alarm tracker: alarms are polled through the AWS SDK and taken in as
// work. They are not tickets, so nothing reads them again or writes back.
package cloudwatch

import (
	"context"
	"errors"
	"regexp"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/config"
	"github.com/aws/aws-sdk-go-v2/credentials"
	"github.com/aws/aws-sdk-go-v2/service/cloudwatch"
	"github.com/aws/aws-sdk-go-v2/service/cloudwatch/types"
	"github.com/aws/smithy-go/middleware"

	"github.com/haandol/milo/server/internal/awssdk"
	"github.com/haandol/milo/server/internal/connectors/events"
	"github.com/haandol/milo/server/internal/connectors/providerhttp"
	"github.com/haandol/milo/server/internal/connectors/trackers/tracker"
	"github.com/haandol/milo/server/internal/connectors/values"
	"github.com/haandol/milo/server/internal/contract/runtime"
	cstore "github.com/haandol/milo/server/internal/contract/store"
	"github.com/haandol/milo/server/internal/domain"
	"github.com/haandol/milo/server/internal/jsjson"
)

// Capabilities: alarms are polled and taken in as work, never re-read or written back.
var Capabilities = events.Capabilities{Creatable: true, Intake: true, Poll: true}

// Tracker reads alarm states with DescribeAlarms.
type Tracker struct {
	// HTTPClient sends the CloudWatch requests; nil uses the SDK's default.
	HTTPClient aws.HTTPClient
	// Ambient are the credentials of a connection whose token is `ambient`; nil loads the default chain.
	Ambient aws.CredentialsProvider
}

// New is the tracker's factory; alarm state is read through the AWS SDK, not the provider HTTP client.
func New(*providerhttp.Client) events.Adapter { return &Tracker{} }

func (*Tracker) Provider() string                  { return "cloudwatch" }
func (*Tracker) Capabilities() events.Capabilities { return Capabilities }

var monitoring = regexp.MustCompile(`^monitoring\.([a-z0-9-]+)\.amazonaws\.com(?:\.cn)?$`)

// errCredential is a token that is not `ambient` or the strict access key object. It has no public category.
var errCredential = errors.New("cloudwatch: credential is not an access key")

func (a *Tracker) credentials(ctx context.Context, token string) (aws.CredentialsProvider, error) {
	if token != "ambient" {
		parsed, err := jsjson.Parse(token)
		if err != nil {
			return nil, errCredential
		}
		key, ok := parsed.(*jsjson.Object)
		if !ok || key == nil {
			return nil, errCredential
		}
		for _, name := range key.Keys() {
			if name != "accessKeyId" && name != "secretAccessKey" && name != "sessionToken" {
				return nil, errCredential
			}
		}
		id, okID := key.String("accessKeyId")
		secret, okSecret := key.String("secretAccessKey")
		session, okSession := key.String("sessionToken")
		if !okID || !okSecret || (key.Has("sessionToken") && !okSession) {
			return nil, errCredential
		}
		return credentials.NewStaticCredentialsProvider(id, secret, session), nil
	}
	if a.Ambient != nil {
		return a.Ambient, nil
	}
	loaded, err := config.LoadDefaultConfig(ctx)
	if err != nil {
		return nil, domain.NewError(domain.ProviderUnavailable)
	}
	return loaded.Credentials, nil
}

// Poll answers every alarm whose name begins with the connection's scope and whose state is ALARM (an
// `alarm` event) or OK (`recovered`), metric and composite alike, read to the last page. The event's time and
// revision are the state transition's, so a reason-only update is the same logical event. Any failure is
// provider_unavailable.
func (a *Tracker) Poll(ctx context.Context, connection cstore.EventConnection, credential events.Credential, _ *string) (events.PolledPage, error) {
	u, err := values.ParseWebURL(connection.Origin)
	if err != nil {
		return events.PolledPage{}, err
	}
	match := monitoring.FindStringSubmatch(u.Hostname())
	if match == nil {
		return events.PolledPage{}, domain.NewError(domain.InvalidInput)
	}
	supplied, err := a.credentials(ctx, credential.Token)
	if err != nil {
		return events.PolledPage{}, err
	}
	client := cloudwatch.New(cloudwatch.Options{Region: match[1], Credentials: supplied, HTTPClient: a.HTTPClient,
		APIOptions: []func(*middleware.Stack) error{awssdk.SendByRead}})
	found := []events.IncomingEvent{}
	var token *string
	for {
		result, err := describe(ctx, client, connection.Scope, token)
		if err != nil {
			return events.PolledPage{}, domain.NewError(domain.ProviderUnavailable)
		}
		alarms := make([]alarm, 0, len(result.MetricAlarms)+len(result.CompositeAlarms))
		for _, m := range result.MetricAlarms {
			alarms = append(alarms, alarm{m.AlarmArn, m.AlarmName, m.StateValue, m.StateTransitionedTimestamp, m.StateReason})
		}
		for _, c := range result.CompositeAlarms {
			alarms = append(alarms, alarm{c.AlarmArn, c.AlarmName, c.StateValue, c.StateTransitionedTimestamp, c.StateReason})
		}
		for _, item := range alarms {
			if item.state != types.StateValueAlarm && item.state != types.StateValueOk {
				continue
			}
			if item.arn == nil || *item.arn == "" || item.name == nil || *item.name == "" || item.transitioned == nil {
				return events.PolledPage{}, domain.NewError(domain.ProviderUnavailable)
			}
			kind := runtime.Recovered
			if item.state == types.StateValueAlarm {
				kind = runtime.Alarm
			}
			body := ""
			if item.reason != nil {
				body = *item.reason
			}
			event, err := tracker.Normalized(tracker.Event{
				ObjectID: *item.arn, OccurredAt: float64(item.transitioned.UnixMilli()), Kind: kind, Title: *item.name, Body: body,
			})
			if err != nil {
				return events.PolledPage{}, domain.NewError(domain.ProviderUnavailable)
			}
			found = append(found, event)
		}
		token = result.NextToken
		if token == nil || *token == "" {
			return events.PolledPage{Events: found, List: true}, nil
		}
	}
}

func describe(ctx context.Context, client *cloudwatch.Client, prefix string, token *string) (*cloudwatch.DescribeAlarmsOutput, error) {
	ctx, cancel := providerhttp.Bounded(ctx)
	defer cancel()
	return client.DescribeAlarms(ctx, &cloudwatch.DescribeAlarmsInput{
		AlarmNamePrefix: aws.String(prefix),
		NextToken:       token,
		MaxRecords:      aws.Int32(100),
		AlarmTypes:      []types.AlarmType{types.AlarmTypeMetricAlarm, types.AlarmTypeCompositeAlarm},
	})
}

type alarm struct {
	arn, name    *string
	state        types.StateValue
	transitioned *time.Time
	reason       *string
}
