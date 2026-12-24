import * as cdk from 'aws-cdk-lib'
import * as waf from 'aws-cdk-lib/aws-wafv2'
import type { Construct } from 'constructs'
import { INSTALLATION_TAG, installationMarkers } from './config.js'

// Authored source and binary uploads retain API-owned validation. Header, path and query rules still block.
export const AUTHORED_BODY_RULES = {
  AWSManagedRulesCommonRuleSet: [
    'SizeRestrictions_BODY',
    'EC2MetaDataSSRF_BODY',
    'GenericLFI_BODY',
    'GenericRFI_BODY',
    'CrossSiteScripting_BODY',
  ],
  AWSManagedRulesKnownBadInputsRuleSet: ['JavaDeserializationRCE_BODY', 'Log4JRCE_BODY', 'ReactJSRCE_BODY'],
} as const

/**
 * The web firewall of the installation's CloudFront distribution. A CloudFront web ACL must be in us-east-1,
 * whatever the operating Region, so it has its own stack there; Platform attaches it to the distribution through
 * its `EdgeWebAclArn` parameter, which the installation command fills from this stack's `WebAclArn` output.
 */
export class EdgeStack extends cdk.Stack {
  constructor(scope: Construct, id: string, props: cdk.StackProps & { namespace: string }) {
    super(scope, id, props)
    cdk.Tags.of(this).add(INSTALLATION_TAG, props.namespace)
    if (this.region !== 'us-east-1') throw new Error('A CloudFront web ACL must be declared in us-east-1')
    // The namespace's own name, by which the removal command recognizes the installation's Edge stack.
    const name = installationMarkers(props.namespace).edge.value
    const webAcl = new waf.CfnWebACL(this, 'WebAcl', {
      name,
      scope: 'CLOUDFRONT',
      defaultAction: { allow: {} },
      visibilityConfig: { cloudWatchMetricsEnabled: true, metricName: name, sampledRequestsEnabled: false },
      rules: Object.entries(AUTHORED_BODY_RULES).map(([rule, bodyRules], priority) => ({
        name: rule,
        priority,
        overrideAction: { none: {} },
        statement: {
          managedRuleGroupStatement: {
            vendorName: 'AWS',
            name: rule,
            ruleActionOverrides: bodyRules.map((body) => ({ name: body, actionToUse: { count: {} } })),
          },
        },
        visibilityConfig: { cloudWatchMetricsEnabled: true, metricName: rule, sampledRequestsEnabled: false },
      })),
    })
    new cdk.CfnOutput(this, 'WebAclArn', { value: webAcl.attrArn })
  }
}
