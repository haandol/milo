import { Template } from 'aws-cdk-lib/assertions'
import { beforeAll, describe, expect, it } from 'vitest'
import { ALARMS, type AlarmRule } from '../src/alarms.js'
import { ROLLBACK_ALARMS, ROLLBACK_MONITORING_MINUTES } from '../src/config.js'
import { FoundationStack } from '../src/foundation-stack.js'
import { PlatformStack } from '../src/platform-stack.js'
import { testApp } from './support/app.js'

type Resource = { Type: string; Properties: Record<string, unknown>; Condition?: string }
type Body = {
  Resources: Record<string, Resource>
  Parameters: Record<string, Record<string, unknown>>
  Conditions: Record<string, unknown>
  Outputs: Record<string, { Value: unknown }>
}
let body: Body

beforeAll(() => {
  const app = testApp('alarms')
  const config = {
    namespace: 'milo',
    region: 'us-east-1',
    model: 'global.openai.gpt-6.1-sol',
  }
  const foundation = new FoundationStack(app, 'MiloFoundation', { config, env: { region: config.region } })
  const platform = new PlatformStack(app, 'MiloPlatform', {
    config,
    foundation,
    env: { region: config.region },
  })
  body = Template.fromStack(platform).toJSON() as Body
})

const of = (type: string) => Object.entries(body.Resources).filter(([, resource]) => resource.Type === type)

describe('the alarm topic', () => {
  it('is created by the stack and named after the installation', () => {
    const topics = of('AWS::SNS::Topic')
    expect(topics.map(([id]) => id)).toEqual(['AlarmTopic'])
    expect(topics[0]![1].Properties).toMatchObject({ TopicName: 'milo-alarms' })
    expect(body.Outputs.AlarmTopicArn!.Value).toEqual({ Ref: 'AlarmTopic' })
  })

  it('subscribes the email of the optional AlarmEmail parameter, and nobody when it is empty', () => {
    const parameter = body.Parameters.AlarmEmail!
    expect(parameter).toMatchObject({ Type: 'String', Default: '' })
    const pattern = new RegExp(parameter.AllowedPattern as string)
    for (const value of ['', 'ops@example.com']) expect(pattern.test(value)).toBe(true)
    for (const value of ['nobody', 'a b@example.com', 'ops@example']) expect(pattern.test(value)).toBe(false)
    expect(body.Conditions.AlarmEmailGiven).toEqual({
      'Fn::Not': [{ 'Fn::Equals': [{ Ref: 'AlarmEmail' }, ''] }],
    })
    const subscriptions = of('AWS::SNS::Subscription')
    expect(subscriptions).toHaveLength(1)
    expect(subscriptions[0]![1]).toMatchObject({
      Condition: 'AlarmEmailGiven',
      Properties: { Protocol: 'email', Endpoint: { Ref: 'AlarmEmail' }, TopicArn: { Ref: 'AlarmTopic' } },
    })
  })

  it('needs no new permission: no role may publish to the topic or write metrics for the alarms', () => {
    const policies = JSON.stringify(of('AWS::IAM::Policy').map(([, policy]) => policy.Properties))
    expect(policies).not.toContain('sns:')
    expect(policies).not.toContain('AlarmTopic')
    expect(of('AWS::SNS::TopicPolicy')).toHaveLength(0)
  })
})

describe('the alarms', () => {
  /** Each alarm's requirement values, as the operating docs state them. */
  const summary = (rule: AlarmRule) => ({
    metrics: rule.measures.map((measure) => `${measure.source}:${measure.metric}:${measure.statistic}`),
    expression: rule.expression ?? null,
    comparison: rule.comparison === 'LessThanThreshold' ? '<' : '>=',
    threshold: rule.threshold,
    period: rule.periodSeconds,
    alarmsOn: `${rule.datapointsToAlarm}/${rule.evaluationPeriods}`,
    missing: rule.missingData,
  })
  const sustained = { period: 300, alarmsOn: '2/3', missing: 'notBreaching', expression: null }
  const platform = (metric: string, statistic = 'Sum', threshold = 1) => ({
    ...sustained,
    metrics: [`${metric}:${statistic}`],
    comparison: '>=',
    threshold,
  })

  it('hold the agreed metrics, thresholds, periods and missing-data treatment', () => {
    expect(Object.fromEntries(Object.entries(ALARMS).map(([name, rule]) => [name, summary(rule)]))).toEqual({
      ConductorExecutionsFailed: platform('conductorMachine:ExecutionsFailed'),
      ConductorExecutionsTimedOut: platform('conductorMachine:ExecutionsTimedOut'),
      ConductorExecutionsAborted: platform('conductorMachine:ExecutionsAborted'),
      DispatcherErrors: platform('dispatcher:Errors'),
      DispatcherThrottles: platform('dispatcher:Throttles'),
      DispatcherDuration: platform('dispatcher:Duration', 'Maximum', 270_000),
      ConductorStepErrors: platform('conductorStep:Errors'),
      ConductorStepThrottles: platform('conductorStep:Throttles'),
      DispatchScheduleDropped: platform('dispatchSchedule:InvocationDroppedCount'),
      DispatchScheduleTargetErrors: platform('dispatchSchedule:TargetErrorCount'),
      // A throttled API request is refused like a failed one, so both count toward the one API alarm.
      GoApiErrors: {
        ...platform('goApi:Errors'),
        metrics: ['goApi:Errors:Sum', 'goApi:Throttles:Sum'],
        expression: 'FILL(errors, 0) + FILL(throttles, 0)',
      },
      // In flight through each of twelve 15-minute periods, 3 hours, with no run end or merge in any of them.
      WorkWithoutProgress: {
        metrics: ['factory:WorkInFlight:Minimum', 'factory:WorkProgressed:Sum'],
        expression: 'IF(inflight > 0 AND progressed == 0, 1, 0)',
        comparison: '>=',
        threshold: 1,
        period: 900,
        alarmsOn: '12/12',
        missing: 'missing',
      },
      EndsAwaitingConfirmation: {
        metrics: ['factory:EndsAwaitingConfirmation:Minimum'],
        expression: null,
        comparison: '>=',
        threshold: 1,
        period: 300,
        alarmsOn: '3/3',
        missing: 'missing',
      },
      InfrastructureFailures: {
        metrics: ['factory:InfrastructureFailureStreak:Maximum'],
        expression: null,
        comparison: '>=',
        threshold: 6,
        period: 300,
        alarmsOn: '1/1',
        missing: 'missing',
      },
      UnansweredReadStops: {
        metrics: ['factory:UnansweredReadStops:Sum'],
        expression: null,
        comparison: '>=',
        threshold: 3,
        period: 3600,
        alarmsOn: '1/1',
        missing: 'notBreaching',
      },
      // The installation's tokens over the dispatcher's 24-hour window reached 80% of its cap, or the cap, in
      // one five-minute period; a period without the gauges is unknown.
      DailyTokensNearLimit: {
        metrics: ['factory:DailyTokens:Maximum', 'factory:DailyTokenLimit:Maximum'],
        expression: 'IF(tokens >= 0.8 * limit, 1, 0)',
        comparison: '>=',
        threshold: 1,
        period: 300,
        alarmsOn: '1/1',
        missing: 'missing',
      },
      DailyTokensAtLimit: {
        metrics: ['factory:DailyTokens:Maximum', 'factory:DailyTokenLimit:Maximum'],
        expression: 'IF(tokens >= limit, 1, 0)',
        comparison: '>=',
        threshold: 1,
        period: 300,
        alarmsOn: '1/1',
        missing: 'missing',
      },
      // The latest judged canary failed, or the day's canary did not start: one five-minute period alarms.
      CanaryFailing: {
        metrics: ['factory:CanaryFailing:Maximum'],
        expression: null,
        comparison: '>=',
        threshold: 1,
        period: 300,
        alarmsOn: '1/1',
        missing: 'missing',
      },
      // A dispatcher that stopped recording its gauges alarms: a period without them counts against it.
      DispatcherSilent: {
        metrics: ['factory:WorkInFlight:SampleCount'],
        expression: null,
        comparison: '<',
        threshold: 1,
        period: 300,
        alarmsOn: '3/3',
        missing: 'breaching',
      },
    })
  })

  it('synthesize each rule on the installation resources, notifying the topic when they alarm and recover', () => {
    const alarms = of('AWS::CloudWatch::Alarm')
    expect(alarms.map(([id]) => id).sort()).toEqual(
      Object.keys(ALARMS)
        .map((name) => `${name}Alarm`)
        .sort()
    )
    const dimension = {
      goApi: { Name: 'FunctionName', Value: { Ref: 'GoApiFunction' } },
      dispatcher: { Name: 'FunctionName', Value: { Ref: 'DispatcherFunction' } },
      conductorStep: { Name: 'FunctionName', Value: { Ref: 'ConductorStepFunction' } },
      conductorMachine: { Name: 'StateMachineArn', Value: { 'Fn::GetAtt': ['ConductorMachine', 'Arn'] } },
      dispatchSchedule: { Name: 'ScheduleGroup', Value: { Ref: 'DispatchScheduleGroup' } },
      factory: { Name: 'Installation', Value: 'milo' },
    }
    const namespaces = {
      goApi: 'AWS/Lambda',
      dispatcher: 'AWS/Lambda',
      conductorStep: 'AWS/Lambda',
      conductorMachine: 'AWS/States',
      dispatchSchedule: 'AWS/Scheduler',
      factory: 'Milo/milo',
    }
    for (const [name, rule] of Object.entries(ALARMS) as [string, AlarmRule][]) {
      const alarm = body.Resources[`${name}Alarm`]!
      const properties = alarm.Properties
      expect(properties).toMatchObject({
        AlarmName: expect.stringMatching(/^milo-[a-z-]+$/),
        ComparisonOperator: rule.comparison,
        Threshold: rule.threshold,
        EvaluationPeriods: rule.evaluationPeriods,
        DatapointsToAlarm: rule.datapointsToAlarm,
        TreatMissingData: rule.missingData,
        ActionsEnabled: true,
        AlarmActions: [{ Ref: 'AlarmTopic' }],
        OKActions: [{ Ref: 'AlarmTopic' }],
      })
      const watched = (measure: AlarmRule['measures'][number]) => ({
        Namespace: namespaces[measure.source],
        MetricName: measure.metric,
        Dimensions: [dimension[measure.source]],
      })
      if (rule.expression) {
        expect(properties.Metrics).toEqual([
          ...rule.measures.map((measure) => ({
            Id: measure.id,
            MetricStat: { Metric: watched(measure), Period: rule.periodSeconds, Stat: measure.statistic },
            ReturnData: false,
          })),
          { Id: 'alarm', Expression: rule.expression, Label: name, ReturnData: true },
        ])
        expect(properties.MetricName).toBeUndefined()
      } else {
        const [measure] = rule.measures
        expect(properties).toMatchObject({
          ...watched(measure!),
          Statistic: measure!.statistic,
          Period: rule.periodSeconds,
        })
      }
      // Only the dispatcher's silence and the canary depend on the dispatcher running: a paused dispatcher
      // reports nothing; the canary's alarm also needs a canary project.
      const conditions: Record<string, string> = {
        DispatcherSilent: 'DispatchIsEnabled',
        CanaryFailing: 'CanaryIsWatched',
      }
      expect(alarm.Condition).toBe(conditions[name])
    }
    expect(new Set(alarms.map(([, alarm]) => alarm.Properties.AlarmName)).size).toBe(alarms.length)
    // 18 alarms in every installation, and the canary's only where it is watched.
    expect(alarms).toHaveLength(19)
    expect(alarms.filter(([, alarm]) => alarm.Condition !== 'CanaryIsWatched')).toHaveLength(18)
    expect(body.Resources.DailyTokensNearLimitAlarm!.Properties.AlarmName).toBe(
      'milo-daily-tokens-near-limit'
    )
    expect(body.Resources.DailyTokensAtLimitAlarm!.Properties.AlarmName).toBe('milo-daily-tokens-at-limit')
    expect(body.Resources.ApiErrorsAlarm).toBeUndefined()
    expect(body.Resources.GoApiErrorsAlarm!.Properties.AlarmName).toBe('milo-go-api-errors')
    expect(body.Resources.WorkWithoutProgressAlarm!.Properties.AlarmName).toBe('milo-work-without-progress')
    expect(body.Resources.CanaryFailingAlarm!.Properties.AlarmName).toBe('milo-canary-failing')
  })

  it('alarm on the API when its invocations fail or are throttled, either alone', () => {
    const rule: AlarmRule = ALARMS.GoApiErrors
    const ids = Object.fromEntries(rule.measures.map((measure) => [measure.metric, measure.id]))
    // The rule's metric math, for the forms it uses: FILL(id, 0) takes a period without a datapoint as zero.
    const value = (counts: Record<string, number>) => {
      const filled = rule.expression!.replace(/FILL\((\w+), 0\)/g, (_, id: string) => {
        const metric = Object.keys(ids).find((name) => ids[name] === id)!
        return String(counts[metric] ?? 0)
      })
      expect(filled, rule.expression).toMatch(/^[\d\s+]+$/)
      return filled.split('+').reduce((sum, term) => sum + Number(term), 0)
    }
    const breaches = (counts: Record<string, number>) => value(counts) >= rule.threshold
    expect(breaches({ Throttles: 1 })).toBe(true)
    expect(breaches({ Errors: 1 })).toBe(true)
    expect(breaches({ Errors: 0, Throttles: 1 })).toBe(true)
    expect(breaches({ Errors: 1, Throttles: 0 })).toBe(true)
    expect(breaches({ Errors: 0, Throttles: 0 })).toBe(false)
    expect(breaches({})).toBe(false)
    // Both counts are of the installation's own API function.
    const metrics = body.Resources.GoApiErrorsAlarm!.Properties.Metrics as {
      MetricStat?: { Metric: { MetricName: string; Dimensions: unknown } }
    }[]
    expect(metrics.flatMap((metric) => (metric.MetricStat ? [metric.MetricStat.Metric] : []))).toEqual([
      expect.objectContaining({
        MetricName: 'Errors',
        Dimensions: [{ Name: 'FunctionName', Value: { Ref: 'GoApiFunction' } }],
      }),
      expect.objectContaining({
        MetricName: 'Throttles',
        Dimensions: [{ Name: 'FunctionName', Value: { Ref: 'GoApiFunction' } }],
      }),
    ])
  })

  it('add no separate throttle, duration or Code Runtime alarm, which existing alarms already cover', () => {
    for (const key of [
      'GoApiThrottles',
      'GoApiDuration',
      'ConductorStepDuration',
      'CodeRuntimeSystemErrors',
      'CodeRuntimeThrottles',
    ]) {
      expect(Object.keys(ALARMS), key).not.toContain(key)
      expect(body.Resources[`${key}Alarm`], key).toBeUndefined()
    }
    const watched = JSON.stringify(of('AWS::CloudWatch::Alarm').map(([, alarm]) => alarm.Properties))
    expect(watched).not.toContain('AWS/Bedrock-AgentCore')
  })

  it('watch the canary only when the CanaryProject parameter names a project and the dispatcher runs', () => {
    const parameter = body.Parameters.CanaryProject!
    expect(parameter).toMatchObject({ Type: 'String', Default: '' })
    const pattern = new RegExp(parameter.AllowedPattern as string)
    for (const value of ['', '0f8e6c1a-2b3d-4e5f-8a9b-0c1d2e3f4a5b']) expect(pattern.test(value)).toBe(true)
    for (const value of ['a b', 'x'.repeat(65), 'p/1']) expect(pattern.test(value)).toBe(false)
    expect(body.Conditions.CanaryIsConfigured).toEqual({
      'Fn::Not': [{ 'Fn::Equals': [{ Ref: 'CanaryProject' }, ''] }],
    })
    expect(body.Conditions.CanaryIsWatched).toEqual({
      'Fn::And': [{ Condition: 'CanaryIsConfigured' }, { Condition: 'DispatchIsEnabled' }],
    })
  })

  it("watch the dispatcher schedule through the installation's own schedule group", () => {
    expect(of('AWS::Scheduler::ScheduleGroup')).toEqual([
      [
        'DispatchScheduleGroup',
        expect.objectContaining({ Properties: expect.objectContaining({ Name: 'milo' }) }),
      ],
    ])
    expect(body.Resources.DispatchSchedule!.Properties).toMatchObject({
      Name: 'milo-dispatch',
      GroupName: { Ref: 'DispatchScheduleGroup' },
    })
  })
})

describe("Platform's rollback alarms", () => {
  it('are at most five unconditional alarms the template declares under their key', () => {
    // CloudFormation takes at most five rollback triggers, each an existing CloudWatch alarm; one on metric math,
    // as the API's errors and throttles, is an alarm like any other.
    expect(ROLLBACK_ALARMS.length).toBeGreaterThan(0)
    expect(ROLLBACK_ALARMS.length).toBeLessThanOrEqual(5)
    for (const key of ROLLBACK_ALARMS) {
      const rule: AlarmRule = ALARMS[key]
      expect(rule.whileDispatching, key).toBeUndefined()
      expect(rule.whileCanary, key).toBeUndefined()
      const alarm = body.Resources[`${key}Alarm`]!
      expect(alarm.Type).toBe('AWS::CloudWatch::Alarm')
      expect(alarm.Condition).toBeUndefined()
      expect(typeof alarm.Properties.AlarmName).toBe('string')
    }
  })

  it('are watched after a Platform update for at least the periods each needs to alarm', () => {
    // A fault from the update's end alarms once it has filled the alarm's datapoints-to-alarm periods.
    for (const key of ROLLBACK_ALARMS)
      expect(ROLLBACK_MONITORING_MINUTES, key).toBeGreaterThanOrEqual(
        (ALARMS[key].datapointsToAlarm * ALARMS[key].periodSeconds) / 60
      )
    // CloudFormation's monitoring time is 0 to 180 minutes.
    expect(ROLLBACK_MONITORING_MINUTES).toBeLessThanOrEqual(180)
  })
})
