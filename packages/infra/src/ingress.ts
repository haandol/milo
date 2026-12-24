import * as cdk from 'aws-cdk-lib'
import * as cloudfront from 'aws-cdk-lib/aws-cloudfront'
import * as origins from 'aws-cdk-lib/aws-cloudfront-origins'
import * as lambda from 'aws-cdk-lib/aws-lambda'
import type * as s3 from 'aws-cdk-lib/aws-s3'
import { LIVE_QUALIFIER } from './contracts.js'

/**
 * CloudFront is the sole public product origin: static files come from the private web bucket and `/api`, and
 * every path below it, from the API's `live` alias through its IAM-authenticated Function URL, which CloudFront
 * signs with Origin Access Control. Only this distribution may invoke that URL. `webAclArn` is the CloudFront web
 * ACL of the Edge stack, absent on a local emulator, which has no association for it.
 */
export function ingress(
  stack: cdk.Stack,
  namespace: string,
  web: s3.IBucket,
  api: { resource: lambda.CfnFunction; alias: lambda.CfnAlias },
  webAclArn: string | undefined
) {
  // The URL of the `live` alias, so a release moves it with the alias. It streams: the Go API answers in the
  // HTTP integration response stream format, which only a response-streaming invocation carries.
  const url = new lambda.CfnUrl(stack, 'GoApiUrl', {
    targetFunctionArn: api.resource.ref,
    qualifier: LIVE_QUALIFIER,
    authType: lambda.FunctionUrlAuthType.AWS_IAM,
    invokeMode: lambda.InvokeMode.RESPONSE_STREAM,
  })
  url.node.addDependency(api.alias)
  const apiAccess = new cloudfront.FunctionUrlOriginAccessControl(stack, 'ApiOriginAccessControl', {
    originAccessControlName: `${namespace}-${stack.region}-api`,
    signing: cloudfront.Signing.SIGV4_ALWAYS,
  })
  // The URL's host, `<url-id>.lambda-url.<region>.on.aws`. The invoke permissions below name the alias and the
  // distribution themselves, which the Function URL origin's own grants would not.
  const origin = new origins.HttpOrigin(cdk.Fn.select(2, cdk.Fn.split('/', url.attrFunctionUrl)), {
    protocolPolicy: cloudfront.OriginProtocolPolicy.HTTPS_ONLY,
    originSslProtocols: [cloudfront.OriginSslPolicy.TLS_V1_2],
    originAccessControlId: apiAccess.originAccessControlId,
    // CloudFront's default quota allows at most 120 seconds for the first byte; the Go API writes its answer's
    // stream once the answer is complete, so a longer request is cut there whatever the Lambda's own timeout.
    readTimeout: cdk.Duration.seconds(120),
  })
  const policy = new cloudfront.OriginRequestPolicy(stack, 'ApiOriginRequestPolicy', {
    // These names are account-global, so source and destination deployments must differ.
    originRequestPolicyName: `${namespace}-${stack.region}-api-origin`,
    cookieBehavior: cloudfront.OriginRequestCookieBehavior.all(),
    queryStringBehavior: cloudfront.OriginRequestQueryStringBehavior.all(),
    // Every viewer header but Host, which must name the Function URL for its signature. CloudFront replaces any
    // viewer Authorization with its own SigV4 signature; the caller's `x-amz-content-sha256` is the body hash it
    // signs, and the installation agent's token travels in `x-milo-agent-token` as the viewer sent it.
    headerBehavior: cloudfront.OriginRequestHeaderBehavior.denyList('Host'),
  })
  const apiBehavior: cloudfront.BehaviorOptions = {
    origin,
    viewerProtocolPolicy: cloudfront.ViewerProtocolPolicy.HTTPS_ONLY,
    allowedMethods: cloudfront.AllowedMethods.ALLOW_ALL,
    cachePolicy: cloudfront.CachePolicy.CACHING_DISABLED,
    originRequestPolicy: policy,
  }
  const staticRewrite = new cloudfront.Function(stack, 'StaticRouteRewrite', {
    runtime: cloudfront.FunctionRuntime.JS_2_0,
    code: cloudfront.FunctionCode.fromInline(`function handler(event) {
  var request = event.request;
  if ((request.method === 'GET' || request.method === 'HEAD') && request.uri.indexOf('.') === -1) {
    request.uri = '/index.html';
  }
  return request;
}`),
  })
  const webAccess = new cloudfront.S3OriginAccessControl(stack, 'WebOriginAccessControl', {
    originAccessControlName: `${namespace}-${stack.region}-web`,
  })
  const distribution = new cloudfront.Distribution(stack, 'Distribution', {
    defaultRootObject: 'index.html',
    minimumProtocolVersion: cloudfront.SecurityPolicyProtocol.TLS_V1_2_2021,
    ...(webAclArn ? { webAclId: webAclArn } : {}),
    defaultBehavior: {
      origin: origins.S3BucketOrigin.withOriginAccessControl(web, { originAccessControl: webAccess }),
      viewerProtocolPolicy: cloudfront.ViewerProtocolPolicy.REDIRECT_TO_HTTPS,
      allowedMethods: cloudfront.AllowedMethods.ALLOW_GET_HEAD_OPTIONS,
      cachePolicy: cloudfront.CachePolicy.CACHING_OPTIMIZED,
      functionAssociations: [
        { eventType: cloudfront.FunctionEventType.VIEWER_REQUEST, function: staticRewrite },
      ],
    },
    additionalBehaviors: { '/api': apiBehavior, '/api/*': apiBehavior },
  })
  // A Function URL call needs both actions; the second only through a Function URL. Both name the alias the
  // URL serves and only this distribution.
  const invoke = (id: string, action: string, extra: Partial<lambda.CfnPermissionProps>) =>
    new lambda.CfnPermission(stack, id, {
      principal: 'cloudfront.amazonaws.com',
      action,
      functionName: api.alias.attrAliasArn,
      sourceArn: distribution.distributionArn,
      ...extra,
    })
  invoke('CloudFrontInvokeGoApiUrl', 'lambda:InvokeFunctionUrl', { functionUrlAuthType: 'AWS_IAM' })
  invoke('CloudFrontInvokeGoApi', 'lambda:InvokeFunction', { invokedViaFunctionUrl: true })
  return { distribution, url, publicUrl: `https://${distribution.distributionDomainName}` }
}
