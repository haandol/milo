// The code of the functions the connection test adds to its copy of the templates. AWS Emulator runs Node.js and
// Python functions only, and gives them no network but its own services.

/** The prefix of the queues between the functions and the relay (see ./relay.mjs). */
export const QUEUES = 'milo-connections'

/**
 * A stand-in for one of Milo's Go functions: it sends its event and its environment, the role's credentials
 * included, to the relay, which runs the Go executable with them, and answers what that answered. `streaming` is the API's: the Go API answers in
 * the HTTP integration response stream format, whose bytes pass through as they are.
 */
export function forwarding(streaming) {
  return `const { randomUUID } = require('node:crypto')
const { SQSClient, GetQueueUrlCommand, SendMessageCommand, ReceiveMessageCommand, DeleteMessageCommand,
  ChangeMessageVisibilityCommand } = require('@aws-sdk/client-sqs')
const sqs = new SQSClient()
const queue = async (kind) => (await sqs.send(new GetQueueUrlCommand({
  QueueName: '${QUEUES}-' + process.env.AWS_LAMBDA_FUNCTION_NAME + '-' + kind }))).QueueUrl
async function forward(event) {
  const id = randomUUID()
  const [requests, replies] = await Promise.all([queue('requests'), queue('replies')])
  await sqs.send(new SendMessageCommand({ QueueUrl: requests,
    MessageBody: JSON.stringify({ id, event, environment: process.env }) }))
  for (;;) {
    const found = await sqs.send(new ReceiveMessageCommand({ QueueUrl: replies, WaitTimeSeconds: 1 }))
    for (const message of found.Messages ?? []) {
      const at = { QueueUrl: replies, ReceiptHandle: message.ReceiptHandle }
      const reply = JSON.parse(message.Body)
      if (reply.id === id) {
        await sqs.send(new DeleteMessageCommand(at))
        return { failed: reply.failed, body: Buffer.from(reply.body, 'base64') }
      }
      // Another invocation's reply: leave it to its owner for a moment, or the two take it from each other.
      await sqs.send(new ChangeMessageVisibilityCommand({ ...at, VisibilityTimeout: 0 }))
      await new Promise((done) => setTimeout(done, 100 + Math.random() * 300))
    }
  }
}
${
  streaming
    ? `exports.handler = awslambda.streamifyResponse(async (event, stream) => {
  const { body } = await forward(event)
  stream.setContentType('application/vnd.awslambda.http-integration-response')
  stream.write(body)
  stream.end()
})`
    : `exports.handler = async (event) => {
  const { failed, body } = await forward(event)
  const answer = JSON.parse(body.toString() || 'null')
  if (!failed) return answer
  throw Object.assign(new Error(answer.errorMessage), { name: answer.errorType })
}`
}
`
}

/**
 * The custom resource that creates the Function URL the emulator's CloudFormation accepts without creating. It
 * answers the URL in AWS's form, by which the emulator's CloudFront finds the function.
 */
export const FUNCTION_URL = `const https = require('node:https')
const { LambdaClient, CreateFunctionUrlConfigCommand } = require('@aws-sdk/client-lambda')
exports.handler = async (event) => {
  const answer = { Status: 'SUCCESS', Data: {}, PhysicalResourceId: event.PhysicalResourceId ?? event.LogicalResourceId,
    StackId: event.StackId, RequestId: event.RequestId, LogicalResourceId: event.LogicalResourceId }
  try {
    if (event.RequestType === 'Create') {
      const { TargetFunctionArn: FunctionName, Qualifier, AuthType, InvokeMode } = event.ResourceProperties
      const created = await new LambdaClient().send(
        new CreateFunctionUrlConfigCommand({ FunctionName, Qualifier, AuthType, InvokeMode }))
      const id = new URL(created.FunctionUrl).pathname.split('/').filter(Boolean).at(-1)
      answer.Data.FunctionUrl = 'https://' + id + '.lambda-url.' + process.env.AWS_REGION + '.on.aws/'
    }
  } catch (error) {
    Object.assign(answer, { Status: 'FAILED', Reason: String(error) })
  }
  const body = JSON.stringify(answer)
  await new Promise((done, fail) => {
    const request = https.request(event.ResponseURL,
      { method: 'PUT', headers: { 'content-type': '', 'content-length': Buffer.byteLength(body) } },
      (response) => response.resume().on('end', done))
    request.on('error', fail)
    request.end(body)
  })
}
`
