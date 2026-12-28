package deploystep

import (
	"context"
	"errors"
	"strconv"
	"strings"

	"github.com/aws/aws-lambda-go/cfn"
	"github.com/aws/aws-sdk-go-v2/aws"
	"github.com/aws/aws-sdk-go-v2/service/cloudwatchlogs"
	logtypes "github.com/aws/aws-sdk-go-v2/service/cloudwatchlogs/types"
)

const runtimeLogPrefix = "/aws/bedrock-agentcore/runtimes/"

type logGroups interface {
	CreateLogGroup(context.Context, *cloudwatchlogs.CreateLogGroupInput, ...func(*cloudwatchlogs.Options)) (*cloudwatchlogs.CreateLogGroupOutput, error)
	DescribeLogGroups(context.Context, *cloudwatchlogs.DescribeLogGroupsInput, ...func(*cloudwatchlogs.Options)) (*cloudwatchlogs.DescribeLogGroupsOutput, error)
	PutRetentionPolicy(context.Context, *cloudwatchlogs.PutRetentionPolicyInput, ...func(*cloudwatchlogs.Options)) (*cloudwatchlogs.PutRetentionPolicyOutput, error)
}

// runtimeLogsStep is the retention of the installation's Code Runtime logs. AgentCore writes them to
// `/aws/bedrock-agentcore/runtimes/<runtime id>-<endpoint>`, creating the group on the first line with no retention.
// The groups are the installation's own (named after its runtime, never shared). Deleting the installation, or
// replacing the runtime, leaves them, as it leaves the Lambda logs.
func runtimeLogsStep(cfg aws.Config) Step {
	return Step{
		Title: "Code Runtime log retention",
		ID:    func(event cfn.Event, _ Properties) string { return "runtime-logs-" + event.LogicalResourceID },
		Ensure: func(ctx context.Context, p Properties) (Data, error) {
			return keepRuntimeLogs(ctx, cloudwatchlogs.NewFromConfig(cfg), p)
		},
	}
}

// keepRuntimeLogs creates the default endpoint's group when it is missing and keeps every group of the runtime for
// the retention the installation's other logs use.
func keepRuntimeLogs(ctx context.Context, client logGroups, p Properties) (Data, error) {
	prefix, group := p["prefix"], p["defaultGroup"]
	days, err := strconv.ParseInt(p["retentionInDays"], 10, 32)
	if err != nil || !strings.HasPrefix(prefix, runtimeLogPrefix) || !strings.HasPrefix(group, prefix) {
		return nil, failure("NotCodeRuntimeLogGroup")
	}
	retention := int32(days)
	// The runtime may have logged already: its group is then kept below like any other of the runtime's groups.
	var exists *logtypes.ResourceAlreadyExistsException
	if _, err := client.CreateLogGroup(ctx, &cloudwatchlogs.CreateLogGroupInput{LogGroupName: &group}); err != nil && !errors.As(err, &exists) {
		return nil, err
	}
	kept := 0
	pages := cloudwatchlogs.NewDescribeLogGroupsPaginator(client, &cloudwatchlogs.DescribeLogGroupsInput{LogGroupNamePrefix: &prefix})
	for pages.HasMorePages() {
		page, err := pages.NextPage(ctx)
		if err != nil {
			return nil, err
		}
		for _, found := range page.LogGroups {
			if aws.ToInt32(found.RetentionInDays) != retention {
				if _, err := client.PutRetentionPolicy(ctx, &cloudwatchlogs.PutRetentionPolicyInput{
					LogGroupName: found.LogGroupName, RetentionInDays: &retention,
				}); err != nil {
					return nil, err
				}
			}
			kept++
		}
	}
	return Data{"LogGroups": strconv.Itoa(kept), "RetentionInDays": strconv.Itoa(int(retention))}, nil
}
