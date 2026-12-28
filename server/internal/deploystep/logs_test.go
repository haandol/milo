package deploystep

import (
	"context"
	"encoding/json"
	"errors"
	"slices"
	"strings"
	"testing"
	"time"

	"github.com/aws/aws-sdk-go-v2/aws"
	cwl "github.com/aws/aws-sdk-go-v2/service/cloudwatchlogs"
	logtypes "github.com/aws/aws-sdk-go-v2/service/cloudwatchlogs/types"
	"github.com/aws/aws-sdk-go-v2/service/cloudwatchomni"
	omnitypes "github.com/aws/aws-sdk-go-v2/service/cloudwatchomni/types"
	"github.com/aws/aws-sdk-go-v2/service/xray"
	xraytypes "github.com/aws/aws-sdk-go-v2/service/xray/types"
)

// region is an account's Region: its log groups, listed one to a page, its trace destination and its Omni domains and
// spaces. Every write is recorded in order.
type region struct {
	names       []string
	retention   map[string]int32
	destination xraytypes.TraceSegmentDestination
	status      string
	domains     []omnitypes.DomainSummary
	spaces      []omnitypes.SpaceSummary
	spaceStatus omnitypes.SpaceStatus
	// spansAfter is how many waits X-Ray needs to create the spans group; negative is never.
	spansAfter int
	now        time.Time
	writes     []string
	policy     string
	role       string
	fail       string
}

const here, account = "ap-northeast-1", "123456789012"

func newRegion(names ...string) *region {
	return &region{names: names, retention: map[string]int32{}, destination: xraytypes.TraceSegmentDestinationXRay,
		status: "ACTIVE", spaceStatus: omnitypes.SpaceStatusActive, now: time.Unix(1_700_000_000, 0)}
}

func (r *region) write(name string) error {
	r.writes = append(r.writes, name)
	if r.fail != "" && strings.HasPrefix(name, r.fail) {
		return errors.New("the call failed")
	}
	return nil
}

func (r *region) CreateLogGroup(_ context.Context, in *cwl.CreateLogGroupInput, _ ...func(*cwl.Options)) (*cwl.CreateLogGroupOutput, error) {
	if slices.Contains(r.names, *in.LogGroupName) {
		return nil, &logtypes.ResourceAlreadyExistsException{}
	}
	r.names = append(r.names, *in.LogGroupName)
	return nil, r.write("create " + *in.LogGroupName)
}

func (r *region) DescribeLogGroups(_ context.Context, in *cwl.DescribeLogGroupsInput, _ ...func(*cwl.Options)) (*cwl.DescribeLogGroupsOutput, error) {
	var found []string
	for _, name := range r.names {
		if strings.HasPrefix(name, *in.LogGroupNamePrefix) {
			found = append(found, name)
		}
	}
	index := len(aws.ToString(in.NextToken))
	if index >= len(found) {
		return &cwl.DescribeLogGroupsOutput{}, nil
	}
	group := logtypes.LogGroup{LogGroupName: &found[index]}
	if days, ok := r.retention[found[index]]; ok {
		group.RetentionInDays = &days
	}
	out := &cwl.DescribeLogGroupsOutput{LogGroups: []logtypes.LogGroup{group}}
	if index+1 < len(found) {
		out.NextToken = aws.String(strings.Repeat("n", index+1))
	}
	return out, nil
}

func (r *region) PutRetentionPolicy(_ context.Context, in *cwl.PutRetentionPolicyInput, _ ...func(*cwl.Options)) (*cwl.PutRetentionPolicyOutput, error) {
	r.retention[*in.LogGroupName] = *in.RetentionInDays
	return nil, r.write("retain " + *in.LogGroupName)
}

func (r *region) PutResourcePolicy(_ context.Context, in *cwl.PutResourcePolicyInput, _ ...func(*cwl.Options)) (*cwl.PutResourcePolicyOutput, error) {
	r.policy = *in.PolicyDocument
	return nil, r.write("policy " + *in.PolicyName)
}

func (r *region) GetTraceSegmentDestination(context.Context, *xray.GetTraceSegmentDestinationInput, ...func(*xray.Options)) (*xray.GetTraceSegmentDestinationOutput, error) {
	return &xray.GetTraceSegmentDestinationOutput{Destination: r.destination, Status: xraytypes.TraceSegmentDestinationStatus(r.status)}, nil
}

func (r *region) UpdateTraceSegmentDestination(_ context.Context, in *xray.UpdateTraceSegmentDestinationInput, _ ...func(*xray.Options)) (*xray.UpdateTraceSegmentDestinationOutput, error) {
	r.destination = in.Destination
	if r.spansAfter == 0 && !slices.Contains(r.names, spansGroup) {
		r.names = append(r.names, spansGroup)
	}
	return nil, r.write("search on")
}

func (r *region) UpdateIndexingRule(_ context.Context, in *xray.UpdateIndexingRuleInput, _ ...func(*xray.Options)) (*xray.UpdateIndexingRuleOutput, error) {
	rule, ok := in.Rule.(*xraytypes.IndexingRuleValueUpdateMemberProbabilistic)
	if !ok || *in.Name != "Default" || *rule.Value.DesiredSamplingPercentage != 1 {
		return nil, errors.New("not the default rule at one percent")
	}
	return nil, r.write("index")
}

func (r *region) ListDomains(context.Context, *cloudwatchomni.ListDomainsInput, ...func(*cloudwatchomni.Options)) (*cloudwatchomni.ListDomainsOutput, error) {
	return &cloudwatchomni.ListDomainsOutput{Items: r.domains}, nil
}

func (r *region) CreateDomain(_ context.Context, in *cloudwatchomni.CreateDomainInput, _ ...func(*cloudwatchomni.Options)) (*cloudwatchomni.CreateDomainOutput, error) {
	return &cloudwatchomni.CreateDomainOutput{Domain: &omnitypes.Domain{DomainId: aws.String("d-new"), Region: aws.String(here)}}, r.write("domain " + *in.Name)
}

func (r *region) GetDomain(context.Context, *cloudwatchomni.GetDomainInput, ...func(*cloudwatchomni.Options)) (*cloudwatchomni.GetDomainOutput, error) {
	return &cloudwatchomni.GetDomainOutput{Domain: &omnitypes.Domain{Status: omnitypes.DomainStatusActive}}, nil
}

func (r *region) ListSpaces(context.Context, *cloudwatchomni.ListSpacesInput, ...func(*cloudwatchomni.Options)) (*cloudwatchomni.ListSpacesOutput, error) {
	return &cloudwatchomni.ListSpacesOutput{Items: r.spaces}, nil
}

func (r *region) CreateSpace(_ context.Context, in *cloudwatchomni.CreateSpaceInput, _ ...func(*cloudwatchomni.Options)) (*cloudwatchomni.CreateSpaceOutput, error) {
	r.role = *in.DataAccessRoleArn
	return &cloudwatchomni.CreateSpaceOutput{Space: &omnitypes.Space{SpaceId: aws.String("s-new"), Name: in.Name, SpaceArn: aws.String("arn:new")}},
		r.write("space " + *in.Name + " in " + *in.DomainId)
}

func (r *region) GetSpace(context.Context, *cloudwatchomni.GetSpaceInput, ...func(*cloudwatchomni.Options)) (*cloudwatchomni.GetSpaceOutput, error) {
	return &cloudwatchomni.GetSpaceOutput{Space: &omnitypes.Space{Status: r.spaceStatus}}, nil
}

func (r *region) ensure(t *testing.T) (Data, error) {
	o := observability{logs: r, traces: r, omni: r, region: here, now: func() time.Time { return r.now },
		wait: func(_ context.Context, d time.Duration) error {
			r.now = r.now.Add(d)
			if r.spansAfter--; r.spansAfter == 0 {
				r.names = append(r.names, spansGroup)
			}
			return nil
		}}
	return o.ensure(t.Context(), Properties{"spaceName": "milo", "domainName": "milo-" + here, "dataAccessRoleArn": "role",
		"account": account, "partition": "aws"})
}

func expect(t *testing.T, data Data, err error, want Data) {
	t.Helper()
	if err != nil {
		t.Fatal(err)
	}
	for key, value := range want {
		if data[key] != value {
			t.Errorf("%s = %q, want %q", key, data[key], value)
		}
	}
}

func TestAnEmptyRegionGetsItsSharedObservability(t *testing.T) {
	t.Parallel()
	r := newRegion()
	r.spansAfter = 3
	data, err := r.ensure(t)
	expect(t, data, err, Data{"SpansCreated": "true", "SpansRetentionInDays": "90", "TransactionSearchEnabled": "true",
		"DomainId": "d-new", "DomainCreated": "true", "SpaceId": "s-new", "SpaceName": "milo", "SpaceArn": "arn:new", "SpaceCreated": "true"})
	want := []string{"policy MiloTransactionSearch", "search on", "index", "retain aws/spans", "domain milo-" + here, "space milo in d-new"}
	if !slices.Equal(r.writes, want) || r.role != "role" {
		t.Errorf("writes %v, role %s", r.writes, r.role)
	}
	var policy struct {
		Statement []struct {
			Effect, Action string
			Principal      map[string]string
			Resource       []string
			Condition      map[string]map[string]string
		}
	}
	if err := json.Unmarshal([]byte(r.policy), &policy); err != nil || len(policy.Statement) != 1 {
		t.Fatalf("policy %s, %v", r.policy, err)
	}
	statement := policy.Statement[0]
	if statement.Effect != "Allow" || statement.Principal["Service"] != "xray.amazonaws.com" || statement.Action != "logs:PutLogEvents" ||
		statement.Condition["StringEquals"]["aws:SourceAccount"] != account ||
		statement.Condition["ArnLike"]["aws:SourceArn"] != "arn:aws:xray:"+here+":"+account+":*" ||
		!slices.Contains(statement.Resource, "arn:aws:logs:"+here+":"+account+":log-group:aws/spans:*") {
		t.Errorf("the policy opens the spans to more than X-Ray of this account: %s", r.policy)
	}
}

func shared(r *region) {
	r.destination = xraytypes.TraceSegmentDestinationCloudWatchLogs
	r.domains = []omnitypes.DomainSummary{
		{DomainId: aws.String("d-elsewhere"), Region: aws.String("us-west-2")},
		{DomainId: aws.String("d-shared"), Region: aws.String(here)},
	}
	r.spaces = []omnitypes.SpaceSummary{
		{SpaceId: aws.String("s-other"), Region: aws.String(here), OwnerAccountId: aws.String("999999999999")},
		{SpaceId: aws.String("s-shared"), Name: aws.String("team"), SpaceArn: aws.String("arn:shared"), Region: aws.String(here), OwnerAccountId: aws.String(account)},
	}
}

func TestWhatAnotherSystemMadeIsUsedUnchanged(t *testing.T) {
	t.Parallel()
	for want, days := range map[string]int32{"30": 30, "never": 0} {
		r := newRegion(spansGroup, "aws/spans-archive")
		shared(r)
		if days > 0 {
			r.retention[spansGroup] = days
		}
		data, err := r.ensure(t)
		expect(t, data, err, Data{"SpansCreated": "false", "SpansRetentionInDays": want, "TransactionSearchEnabled": "false",
			"DomainId": "d-shared", "DomainCreated": "false", "SpaceId": "s-shared", "SpaceName": "team", "SpaceArn": "arn:shared", "SpaceCreated": "false"})
		if len(r.writes) != 0 {
			t.Errorf("writes %v", r.writes)
		}
	}
}

func TestADomainWithOtherAccountsSpacesGetsTheInstallationsSpace(t *testing.T) {
	t.Parallel()
	r := newRegion(spansGroup)
	shared(r)
	r.spaces = []omnitypes.SpaceSummary{r.spaces[0],
		{SpaceId: aws.String("s-far"), Region: aws.String("us-west-2"), OwnerAccountId: aws.String(account)}}
	data, err := r.ensure(t)
	expect(t, data, err, Data{"DomainId": "d-shared", "DomainCreated": "false", "SpaceId": "s-new", "SpaceCreated": "true"})
	if !slices.Equal(r.writes, []string{"space milo in d-shared"}) {
		t.Errorf("writes %v", r.writes)
	}
}

func TestASpansGroupThatWasThereKeepsItsRetention(t *testing.T) {
	t.Parallel()
	r := newRegion(spansGroup)
	shared(r)
	r.destination = xraytypes.TraceSegmentDestinationXRay
	data, err := r.ensure(t)
	expect(t, data, err, Data{"SpansCreated": "false", "SpansRetentionInDays": "never", "TransactionSearchEnabled": "true"})
	if slices.Contains(r.writes, "retain "+spansGroup) {
		t.Error("the retention of someone else's group was changed")
	}
}

func TestAFailedTransactionSearchIsTurnedOnAgain(t *testing.T) {
	t.Parallel()
	r := newRegion(spansGroup)
	shared(r)
	r.status = "FAILED"
	data, err := r.ensure(t)
	expect(t, data, err, Data{"TransactionSearchEnabled": "true"})
}

func TestASpansGroupThatNeverAppearsIsReportedMissing(t *testing.T) {
	t.Parallel()
	r := newRegion()
	shared(r)
	r.destination, r.spansAfter = xraytypes.TraceSegmentDestinationXRay, -1
	started := r.now
	data, err := r.ensure(t)
	expect(t, data, err, Data{"SpansCreated": "true", "SpansRetentionInDays": "missing"})
	if waited := r.now.Sub(started); waited != spansWait {
		t.Errorf("waited %s", waited)
	}
}

func TestASpaceThatDoesNotBecomeActiveFailsTheStep(t *testing.T) {
	t.Parallel()
	for _, status := range []omnitypes.SpaceStatus{"CREATE_FAILED", "DELETING", "CREATING"} {
		r := newRegion(spansGroup)
		shared(r)
		r.spaceStatus = status
		if _, err := r.ensure(t); name(err) != "NotActive" {
			t.Errorf("%s: %v", status, err)
		}
	}
	r := newRegion(spansGroup)
	r.fail = "policy"
	if _, err := r.ensure(t); err == nil || slices.Contains(r.writes, "search on") {
		t.Errorf("Transaction Search went on without its policy: %v, %v", err, r.writes)
	}
}

const runtimePrefix = "/aws/bedrock-agentcore/runtimes/milo_code-AbCdEf1234-"

func TestEveryLogGroupOfTheRuntimeIsKeptForTheRetention(t *testing.T) {
	t.Parallel()
	other := "/aws/bedrock-agentcore/runtimes/other_code-Zz9-DEFAULT"
	properties := Properties{"prefix": runtimePrefix, "defaultGroup": runtimePrefix + "DEFAULT", "retentionInDays": "30"}
	r := newRegion(other, runtimePrefix+"canary", runtimePrefix+"kept")
	r.retention[runtimePrefix+"kept"] = 30
	data, err := keepRuntimeLogs(t.Context(), r, properties)
	expect(t, data, err, Data{"LogGroups": "3", "RetentionInDays": "30"})
	want := []string{"create " + runtimePrefix + "DEFAULT", "retain " + runtimePrefix + "canary", "retain " + runtimePrefix + "DEFAULT"}
	if !slices.Equal(r.writes, want) {
		t.Errorf("writes %v", r.writes)
	}
	// A second run finds the group there and changes nothing.
	r.writes = nil
	if data, err = keepRuntimeLogs(t.Context(), r, properties); err != nil || data["LogGroups"] != "3" || len(r.writes) != 0 {
		t.Errorf("data %v, error %v, writes %v", data, err, r.writes)
	}
}

func TestOnlyTheRuntimesLogGroupsAreTouched(t *testing.T) {
	t.Parallel()
	for name, properties := range map[string]Properties{
		"another service's prefix": {"prefix": "/aws/lambda/", "defaultGroup": "/aws/lambda/DEFAULT", "retentionInDays": "30"},
		"a group outside":          {"prefix": runtimePrefix, "defaultGroup": "/aws/lambda/x", "retentionInDays": "30"},
		"no retention":             {"prefix": runtimePrefix, "defaultGroup": runtimePrefix + "DEFAULT"},
	} {
		r := newRegion("/aws/lambda/x")
		if _, err := keepRuntimeLogs(t.Context(), r, properties); err == nil || len(r.writes) != 0 {
			t.Errorf("%s: error %v, writes %v", name, err, r.writes)
		}
	}
}
