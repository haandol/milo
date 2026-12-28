package deploystep

import (
	"context"
	"encoding/json"
	"fmt"
	"regexp"
	"strconv"
	"time"

	"github.com/aws/aws-lambda-go/cfn"
	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/cloudwatchlogs"
	logtypes "github.com/aws/aws-sdk-go-v2/service/cloudwatchlogs/types"
	"github.com/aws/aws-sdk-go-v2/service/cloudwatchomni"
	omnitypes "github.com/aws/aws-sdk-go-v2/service/cloudwatchomni/types"
	"github.com/aws/aws-sdk-go-v2/service/xray"
	xraytypes "github.com/aws/aws-sdk-go-v2/service/xray/types"
)

const (
	spansGroup           = "aws/spans"
	spansRetention int32 = 90
	// spansWait is how long the step waits for X-Ray to create the spans group once it turned Transaction Search on.
	spansWait = time.Minute
	// pollEvery is the time between two looks at something the step waits for.
	pollEvery = 5 * time.Second
	// answerTime is what the step keeps of the function's time to answer CloudFormation.
	answerTime = 30 * time.Second
)

type spanLogs interface {
	logGroups
	PutResourcePolicy(context.Context, *cloudwatchlogs.PutResourcePolicyInput, ...func(*cloudwatchlogs.Options)) (*cloudwatchlogs.PutResourcePolicyOutput, error)
}

type traces interface {
	GetTraceSegmentDestination(context.Context, *xray.GetTraceSegmentDestinationInput, ...func(*xray.Options)) (*xray.GetTraceSegmentDestinationOutput, error)
	UpdateTraceSegmentDestination(context.Context, *xray.UpdateTraceSegmentDestinationInput, ...func(*xray.Options)) (*xray.UpdateTraceSegmentDestinationOutput, error)
	UpdateIndexingRule(context.Context, *xray.UpdateIndexingRuleInput, ...func(*xray.Options)) (*xray.UpdateIndexingRuleOutput, error)
}

type omni interface {
	cloudwatchomni.ListDomainsAPIClient
	cloudwatchomni.ListSpacesAPIClient
	CreateDomain(context.Context, *cloudwatchomni.CreateDomainInput, ...func(*cloudwatchomni.Options)) (*cloudwatchomni.CreateDomainOutput, error)
	GetDomain(context.Context, *cloudwatchomni.GetDomainInput, ...func(*cloudwatchomni.Options)) (*cloudwatchomni.GetDomainOutput, error)
	CreateSpace(context.Context, *cloudwatchomni.CreateSpaceInput, ...func(*cloudwatchomni.Options)) (*cloudwatchomni.CreateSpaceOutput, error)
	GetSpace(context.Context, *cloudwatchomni.GetSpaceInput, ...func(*cloudwatchomni.Options)) (*cloudwatchomni.GetSpaceOutput, error)
}

// observability is the step's clients, Region and clock.
type observability struct {
	logs   spanLogs
	traces traces
	omni   omni
	region string
	now    func() time.Time
	wait   func(context.Context, time.Duration) error
}

// observabilityStep is the operating Region's shared observability, created only when missing. Transaction Search, its
// `aws/spans` log group and the Omni domain and space are one per account and Region and may already serve other
// systems. An existing one is used as it is: never owned, changed or deleted. Deleting the installation leaves every
// one in place, whoever created it.
func observabilityStep(cfg aws.Config) Step {
	return Step{
		Title: "Shared observability",
		ID:    func(event cfn.Event, _ Properties) string { return "shared-observability-" + event.LogicalResourceID },
		Ensure: func(ctx context.Context, p Properties) (Data, error) {
			o := observability{
				logs:   cloudwatchlogs.NewFromConfig(cfg),
				traces: xray.NewFromConfig(cfg),
				omni:   cloudwatchomni.NewFromConfig(cfg),
				region: cfg.Region,
				now:    time.Now,
				wait:   wait,
			}
			return o.ensure(ctx, p)
		},
	}
}

// ensure creates what is missing and reports what it found; it changes nothing that existed.
func (o observability) ensure(ctx context.Context, p Properties) (Data, error) {
	deadline := o.now().Add(9 * time.Minute)
	if end, ok := ctx.Deadline(); ok {
		deadline = end.Add(-answerTime)
	}
	// Read before Transaction Search is turned on: a group that was there is someone else's.
	existing, err := o.spans(ctx)
	if err != nil {
		return nil, err
	}
	enabled, err := o.transactionSearch(ctx, p)
	if err != nil {
		return nil, err
	}
	created := existing == nil && enabled
	retention := "missing"
	switch {
	case created:
		if retention, err = o.retainSpans(ctx, earlier(deadline, o.now().Add(spansWait))); err != nil {
			return nil, err
		}
	case existing != nil && existing.RetentionInDays != nil:
		retention = strconv.Itoa(int(*existing.RetentionInDays))
	case existing != nil:
		retention = "never"
	}
	data, err := o.space(ctx, p, deadline)
	if err != nil {
		return nil, err
	}
	data["SpansCreated"] = strconv.FormatBool(created)
	data["SpansRetentionInDays"] = retention
	data["TransactionSearchEnabled"] = strconv.FormatBool(enabled)
	return data, nil
}

func earlier(a, b time.Time) time.Time {
	if a.Before(b) {
		return a
	}
	return b
}

func (o observability) spans(ctx context.Context) (*logtypes.LogGroup, error) {
	found, err := o.logs.DescribeLogGroups(ctx, &cloudwatchlogs.DescribeLogGroupsInput{LogGroupNamePrefix: aws.String(spansGroup)})
	if err != nil {
		return nil, err
	}
	for _, group := range found.LogGroups {
		if aws.ToString(group.LogGroupName) == spansGroup {
			return &group, nil
		}
	}
	return nil, nil
}

// retainSpans sets the retention of a spans group this installation caused: names under `aws/` are reserved, so X-Ray
// creates the group when Transaction Search is turned on, without an expiry. One that has not appeared by the deadline
// is reported as missing, which release verification refuses.
func (o observability) retainSpans(ctx context.Context, deadline time.Time) (string, error) {
	for {
		group, err := o.spans(ctx)
		if err != nil {
			return "", err
		}
		if group != nil {
			break
		}
		if !o.now().Before(deadline) {
			return "missing", nil
		}
		if err := o.wait(ctx, pollEvery); err != nil {
			return "", err
		}
	}
	if _, err := o.logs.PutRetentionPolicy(ctx, &cloudwatchlogs.PutRetentionPolicyInput{
		LogGroupName: aws.String(spansGroup), RetentionInDays: aws.Int32(spansRetention),
	}); err != nil {
		return "", err
	}
	return strconv.Itoa(int(spansRetention)), nil
}

// transactionSearch turns Transaction Search on when it is off and reports whether it did.
func (o observability) transactionSearch(ctx context.Context, p Properties) (bool, error) {
	current, err := o.traces.GetTraceSegmentDestination(ctx, &xray.GetTraceSegmentDestinationInput{})
	if err != nil {
		return false, err
	}
	if current.Destination == xraytypes.TraceSegmentDestinationCloudWatchLogs && string(current.Status) != "FAILED" {
		return false, nil
	}
	policy, err := spansPolicy(p["partition"], o.region, p["account"])
	if err != nil {
		return false, err
	}
	if _, err := o.logs.PutResourcePolicy(ctx, &cloudwatchlogs.PutResourcePolicyInput{
		PolicyName: aws.String("MiloTransactionSearch"), PolicyDocument: &policy,
	}); err != nil {
		return false, err
	}
	if _, err := o.traces.UpdateTraceSegmentDestination(ctx, &xray.UpdateTraceSegmentDestinationInput{
		Destination: xraytypes.TraceSegmentDestinationCloudWatchLogs,
	}); err != nil {
		return false, err
	}
	if _, err := o.traces.UpdateIndexingRule(ctx, &xray.UpdateIndexingRuleInput{
		Name: aws.String("Default"),
		Rule: &xraytypes.IndexingRuleValueUpdateMemberProbabilistic{
			Value: xraytypes.ProbabilisticRuleValueUpdate{DesiredSamplingPercentage: aws.Float64(1)},
		},
	}); err != nil {
		return false, err
	}
	return true, nil
}

// spansPolicy lets X-Ray of this account alone write spans; it is added only when this installation turns Transaction
// Search on.
func spansPolicy(partition, region, account string) (string, error) {
	group := func(name string) string {
		return fmt.Sprintf("arn:%s:logs:%s:%s:log-group:%s:*", partition, region, account, name)
	}
	document, err := json.Marshal(map[string]any{
		"Version": "2012-10-17",
		"Statement": []any{map[string]any{
			"Sid":       "TransactionSearchXRayAccess",
			"Effect":    "Allow",
			"Principal": map[string]string{"Service": "xray.amazonaws.com"},
			"Action":    "logs:PutLogEvents",
			"Resource":  []string{group(spansGroup), group("/aws/application-signals/data")},
			"Condition": map[string]any{
				"ArnLike":      map[string]string{"aws:SourceArn": fmt.Sprintf("arn:%s:xray:%s:%s:*", partition, region, account)},
				"StringEquals": map[string]string{"aws:SourceAccount": account},
			},
		}},
	})
	return string(document), err
}

// space finds the Region's Omni domain and the account's space in it, creating each that is missing.
func (o observability) space(ctx context.Context, p Properties, deadline time.Time) (Data, error) {
	domainID, domainCreated := "", false
	domains := cloudwatchomni.NewListDomainsPaginator(o.omni, &cloudwatchomni.ListDomainsInput{})
	for domains.HasMorePages() && domainID == "" {
		page, err := domains.NextPage(ctx)
		if err != nil {
			return nil, err
		}
		for _, item := range page.Items {
			if domainID == "" && aws.ToString(item.Region) == o.region {
				domainID = aws.ToString(item.DomainId)
			}
		}
	}
	if domainID == "" {
		created, err := o.omni.CreateDomain(ctx, &cloudwatchomni.CreateDomainInput{
			Name:              aws.String(p["domainName"]),
			IdentityProviders: []omnitypes.IdentityProvider{omnitypes.IdentityProviderIam},
		})
		if err != nil {
			return nil, err
		}
		if created.Domain == nil {
			return nil, failure("MissingDomain")
		}
		domainID, domainCreated = aws.ToString(created.Domain.DomainId), true
	}
	if err := o.active(ctx, deadline, func() (string, error) {
		read, err := o.omni.GetDomain(ctx, &cloudwatchomni.GetDomainInput{DomainId: &domainID})
		if err != nil || read.Domain == nil {
			return "", err
		}
		return string(read.Domain.Status), nil
	}); err != nil {
		return nil, err
	}
	// An account has one space per Region, so its existing one is used whatever its name; the domain of an
	// organization also lists the spaces of other accounts.
	var spaceID, spaceName, spaceARN string
	spaceCreated := false
	spaces := cloudwatchomni.NewListSpacesPaginator(o.omni, &cloudwatchomni.ListSpacesInput{DomainId: &domainID})
	for spaces.HasMorePages() && spaceID == "" {
		page, err := spaces.NextPage(ctx)
		if err != nil {
			return nil, err
		}
		for _, item := range page.Items {
			if spaceID == "" && aws.ToString(item.Region) == o.region && aws.ToString(item.OwnerAccountId) == p["account"] {
				spaceID, spaceName, spaceARN = aws.ToString(item.SpaceId), aws.ToString(item.Name), aws.ToString(item.SpaceArn)
			}
		}
	}
	if spaceID == "" {
		created, err := o.omni.CreateSpace(ctx, &cloudwatchomni.CreateSpaceInput{
			Name: aws.String(p["spaceName"]), DomainId: &domainID, DataAccessRoleArn: aws.String(p["dataAccessRoleArn"]),
		})
		if err != nil {
			return nil, err
		}
		if created.Space == nil {
			return nil, failure("MissingSpace")
		}
		spaceID, spaceName, spaceARN = aws.ToString(created.Space.SpaceId), aws.ToString(created.Space.Name), aws.ToString(created.Space.SpaceArn)
		spaceCreated = true
	}
	if err := o.active(ctx, deadline, func() (string, error) {
		read, err := o.omni.GetSpace(ctx, &cloudwatchomni.GetSpaceInput{SpaceId: &spaceID})
		if err != nil || read.Space == nil {
			return "", err
		}
		return string(read.Space.Status), nil
	}); err != nil {
		return nil, err
	}
	return Data{
		"DomainId":      domainID,
		"DomainCreated": strconv.FormatBool(domainCreated),
		"SpaceId":       spaceID,
		"SpaceName":     spaceName,
		"SpaceArn":      spaceARN,
		"SpaceCreated":  strconv.FormatBool(spaceCreated),
	}, nil
}

// ended are the statuses that never become active.
var ended = regexp.MustCompile(`(?i)FAIL|DELET`)

// active waits until the status read is ACTIVE, at most until the deadline.
func (o observability) active(ctx context.Context, deadline time.Time, read func() (string, error)) error {
	for {
		status, err := read()
		if err != nil {
			return err
		}
		if status == "ACTIVE" {
			return nil
		}
		if ended.MatchString(status) || o.now().After(deadline) {
			return failure("NotActive")
		}
		if err := o.wait(ctx, pollEvery); err != nil {
			return err
		}
	}
}
