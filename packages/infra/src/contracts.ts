import * as cdk from 'aws-cdk-lib'
import * as iam from 'aws-cdk-lib/aws-iam'

export const SOURCE_COMMIT_PATTERN = '^[a-f0-9]{40}$'
export const LIVE_QUALIFIER = 'live'
/** AgentCore's own endpoint, which moves to each new Runtime version the moment that version is ready. */
export const RUNTIME_QUALIFIER = 'DEFAULT'
export const API_STREAM_TIMEOUT_SECONDS = 900
export const RUNTIME_MAX_LIFETIME_SECONDS = 8 * 60 * 60
export const RUNTIME_IDLE_SECONDS = 60
/** Where the Code Runtime mounts its per-session storage when it is enabled. */
export const CODE_SESSION_STORAGE = '/mnt/milo'
/**
 * Seconds a conductor's state machine waits between two steps of a run. A step reads running work once and
 * returns, so this wait, which holds no compute, is about how often running work is looked at. A cancellation or
 * the end of the active-time allowance during the wait is seen by the next step's first look at the run, whose
 * termination grace counts from the recorded time, so the wait must stay well inside that 30-second grace.
 */
export const CONDUCTOR_WAIT_SECONDS = 10
/** The announcement of a committed change that starts a dispatcher pass; see `CONTROL_EVENT_SOURCE`. */
export const CONTROL_EVENT_SOURCE = 'milo.control'
export const CONTROL_EVENT_TYPE = 'Milo state changed'

/**
 * An optional email deployment parameter, empty by default, and the condition that one was given: what needs
 * the address exists only under that condition.
 */
export function optionalEmail(
  stack: cdk.Stack,
  id: string,
  description: string
): { parameter: cdk.CfnParameter; given: cdk.CfnCondition } {
  const parameter = new cdk.CfnParameter(stack, id, {
    type: 'String',
    default: '',
    allowedPattern: '^(?:[^@\\s]+@[^@\\s]+\\.[^@\\s]+)?$',
    description,
  })
  const given = new cdk.CfnCondition(stack, `${id}Given`, {
    expression: cdk.Fn.conditionNot(cdk.Fn.conditionEquals(parameter.valueAsString, '')),
  })
  return { parameter, given }
}

/** No default can accidentally select a mutable or unreviewed production image. */
export function sourceCommit(stack: cdk.Stack, component: string): cdk.CfnParameter {
  return new cdk.CfnParameter(stack, `${component}SourceCommit`, {
    type: 'String',
    allowedPattern: SOURCE_COMMIT_PATTERN,
    description: `Reviewed ${component} source commit (40 lowercase hex); image publications must be ARM64 and immutable.`,
  })
}

/** Only this account's AgentCore runtimes can assume a runtime execution role. */
export function runtimePrincipal(stack: cdk.Stack): iam.ServicePrincipal {
  return new iam.ServicePrincipal('bedrock-agentcore.amazonaws.com', {
    conditions: {
      StringEquals: { 'aws:SourceAccount': stack.account },
      ArnLike: {
        'aws:SourceArn': stack.formatArn({
          service: 'bedrock-agentcore',
          resource: 'runtime',
          resourceName: '*',
          arnFormat: cdk.ArnFormat.SLASH_RESOURCE_NAME,
        }),
      },
    },
  })
}

/** Bind callers to a runtime and its default endpoint; never grant access to all runtimes. */
export function runtimeInvocation(runtimeArn: string, actions: string[]): iam.PolicyStatement {
  return new iam.PolicyStatement({
    actions,
    resources: [runtimeArn, `${runtimeArn}/runtime-endpoint/${RUNTIME_QUALIFIER}`],
  })
}
