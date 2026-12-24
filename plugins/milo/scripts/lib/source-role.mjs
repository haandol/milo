// The CodeCommit delegation role: only Milo's API and control-step roles (Foundation stack outputs ApiRoleArn and
// WorkerRoleArn) may assume it, and only with the external ID the skill generated, which goes nowhere but the
// role's trust policy and the project's connection. Its permissions are scoped to the repository and the
// required CI project.
import { randomBytes } from 'node:crypto'
import { SetupError, missing, withSecretFile } from './io.mjs'

export const SOURCE_POLICY = 'milo-source'
const TAG = { Key: 'milo-setup', Value: 'source-role' }

/** The delegation role's name for a repository, unless the operator chose one. */
export function sourceRoleName(repository, chosen) {
  if (chosen) return chosen
  const name = 'milo-source-' + repository.replace(/[^\w+=,.@-]/g, '-')
  return name.length <= 64 ? name : name.slice(0, 64)
}

/** The role's ARN in the repository's account. */
export const sourceRoleArn = (partition, account, name) => `arn:${partition}:iam::${account}:role/${name}`

/** The trust policy: exactly the two Milo roles, with the external ID. */
export const trustPolicy = (principals, externalId) => ({
  Version: '2012-10-17',
  Statement: [
    {
      Effect: 'Allow',
      Principal: { AWS: [...principals] },
      Action: 'sts:AssumeRole',
      Condition: { StringEquals: { 'sts:ExternalId': externalId } },
    },
  ],
})

/** The refs Milo's control service writes: its work branches, `milo/<name>`. */
export const WORK_BRANCH_REFS = 'refs/heads/milo/*'

/**
 * The CodeCommit actions that move, create or delete a ref and carry `codecommit:References`. Pull request merges
 * (MergePullRequestBy*) are left out: they are the approved way the base branch changes.
 * CreateUnreferencedMergeCommit writes no ref, so it stays allowed.
 */
export const REF_WRITES = [
  'codecommit:GitPush',
  'codecommit:CreateBranch',
  'codecommit:DeleteBranch',
  'codecommit:CreateCommit',
  'codecommit:PutFile',
  'codecommit:DeleteFile',
  'codecommit:MergeBranchesByFastForward',
  'codecommit:MergeBranchesBySquash',
  'codecommit:MergeBranchesByThreeWay',
]

/** The permission policy of docs/installation.md, scoped to the repository and the required CI projects. */
export function permissionPolicy({ partition, account, repositoryArn, projectArns }) {
  return {
    Version: '2012-10-17',
    Statement: [
      // An explicit deny holds whatever else is attached to the role. `...IfExists` without a `Null` guard also
      // denies a request that names no ref, so every Git push is refused (Milo never pushes over Git).
      {
        Sid: 'OnlyMiloWorkBranches',
        Effect: 'Deny',
        Resource: repositoryArn,
        Action: [...REF_WRITES],
        Condition: { StringNotLikeIfExists: { 'codecommit:References': WORK_BRANCH_REFS } },
      },
      {
        Sid: 'Repository',
        Effect: 'Allow',
        Resource: repositoryArn,
        Action: [
          'codecommit:GetRepository',
          'codecommit:GetBranch',
          'codecommit:GetCommit',
          'codecommit:GetFolder',
          'codecommit:GetFile',
          'codecommit:GetBlob',
          'codecommit:GetDifferences',
          'codecommit:GetMergeConflicts',
          'codecommit:ListPullRequests',
          'codecommit:GetPullRequest',
          'codecommit:CreateBranch',
          'codecommit:CreateCommit',
          'codecommit:CreatePullRequest',
          'codecommit:UpdatePullRequestTitle',
          'codecommit:UpdatePullRequestDescription',
          'codecommit:CreateUnreferencedMergeCommit',
          'codecommit:MergeBranchesByFastForward',
          'codecommit:GetCommentsForPullRequest',
          'codecommit:PostCommentForPullRequest',
          'codecommit:UpdateComment',
          'codecommit:CreatePullRequestApprovalRule',
          'codecommit:UpdatePullRequestApprovalRuleContent',
          'codecommit:DeletePullRequestApprovalRule',
          'codecommit:GetPullRequestApprovalStates',
          'codecommit:EvaluatePullRequestApprovalRules',
          'codecommit:MergePullRequestByFastForward',
          'codecommit:UpdatePullRequestStatus',
          'codecommit:DeleteBranch',
        ],
      },
      ...(projectArns.length
        ? [
            {
              Sid: 'RequiredCi',
              Effect: 'Allow',
              Resource: projectArns.length === 1 ? projectArns[0] : [...projectArns],
              Action: ['codebuild:ListBuildsForProject', 'codebuild:BatchGetBuilds', 'codebuild:StartBuild'],
            },
          ]
        : []),
      {
        Sid: 'Reviewers',
        Effect: 'Allow',
        Resource: [
          `arn:${partition}:iam::${account}:user/*`,
          `arn:${partition}:iam::${account}:role/aws-reserved/sso.amazonaws.com/*`,
        ],
        Action: ['iam:GetUser', 'iam:GetRole', 'iam:SimulatePrincipalPolicy'],
      },
    ],
  }
}

/** A policy document as the IAM CLI returns it (an object, or URL-encoded JSON). */
function document(value) {
  if (value && typeof value === 'object') return value
  try {
    return JSON.parse(decodeURIComponent(String(value)))
  } catch {
    return null
  }
}

/** JSON with sorted object keys and sorted string lists, so equal policies compare equal. */
function canonical(value) {
  return JSON.stringify(value, (_key, item) => {
    if (Array.isArray(item) && item.every((entry) => typeof entry === 'string')) return [...item].sort()
    if (item && typeof item === 'object' && !Array.isArray(item))
      return Object.fromEntries(Object.entries(item).sort(([a], [b]) => (a < b ? -1 : a > b ? 1 : 0)))
    return item
  })
}

/**
 * The external ID of a trust policy that lets exactly `principals` assume the role with an external ID, or null
 * when the policy says anything else.
 */
export function trustedExternalId(policy, principals) {
  const statements = document(policy)?.Statement
  if (!Array.isArray(statements) || statements.length !== 1) return null
  const [statement] = statements
  const named = [statement?.Principal?.AWS].flat().filter(Boolean)
  const actions = [statement?.Action].flat()
  const externalId = statement?.Condition?.StringEquals?.['sts:ExternalId']
  const conditions = Object.keys(statement?.Condition ?? {})
  const keys = Object.keys(statement?.Condition?.StringEquals ?? {})
  const exact =
    statement?.Effect === 'Allow' &&
    actions.length === 1 &&
    actions[0] === 'sts:AssumeRole' &&
    named.length === principals.length &&
    principals.every((principal) => named.includes(principal)) &&
    Object.keys(statement?.Principal ?? {}).length === 1 &&
    conditions.length === 1 &&
    keys.length === 1 &&
    typeof externalId === 'string'
  return exact ? externalId : null
}

/** The Foundation stack's two role ARNs, which alone may assume the delegation role. */
export function foundationPrincipals(installation) {
  const api = installation?.foundation?.ApiRoleArn
  const worker = installation?.foundation?.WorkerRoleArn
  return api && worker ? [api, worker] : null
}

/** The role as it is: missing, or its trust policy, tags and inline policy. */
export async function roleState(run, name) {
  let role
  try {
    role = (await run.aws('iam', 'get-role', ['--role-name', name]))?.Role
  } catch (error) {
    if (missing(error)) return null
    throw error
  }
  let inline = null
  try {
    inline = document(
      (await run.aws('iam', 'get-role-policy', ['--role-name', name, '--policy-name', SOURCE_POLICY]))
        ?.PolicyDocument
    )
  } catch (error) {
    if (!missing(error)) throw error
  }
  const tags = role?.Tags ?? []
  return {
    arn: String(role?.Arn ?? ''),
    trust: role?.AssumeRolePolicyDocument,
    ours: tags.some((tag) => tag?.Key === TAG.Key && tag?.Value === TAG.Value),
    inline,
  }
}

/**
 * The external ID of the delegation role, read back from its trust policy for the connection step. It stays in
 * memory; nothing prints it.
 */
export async function delegationExternalId(run, name, principals) {
  const state = await roleState(run, name)
  if (!state) throw new SetupError('source_role_missing', `the delegation role ${name} does not exist yet`)
  const externalId = trustedExternalId(state.trust, principals)
  if (!externalId)
    throw new SetupError(
      'source_role_mismatch',
      `the trust policy of ${name} does not name exactly the installation's API and control-step roles with an external ID`
    )
  return externalId
}

/**
 * The `source-role` subcommand, for a CodeCommit repository.
 * @param {import('./run.mjs').Run} run
 * @param {{ facts: any, identity: any, installation: any, ci: any }} context
 */
export async function sourceRoleStep(run, { facts, identity, installation, ci }) {
  if (facts.provider !== 'codecommit') {
    run.confirm([])
    run.result.sourceRole = null
    run.result.note = 'a GitHub repository connects with the token the operator names; no delegation role'
    return
  }
  const name = sourceRoleName(facts.name, run.options.roleName)
  const arn = sourceRoleArn(identity.partition, ci.account, name)
  run.result.sourceRole = { name, arn }
  const desired = permissionPolicy({
    partition: identity.partition,
    account: ci.account,
    repositoryArn: ci.repositoryArn,
    projectArns: ci.projectArns,
  })
  const scope = `${ci.repositoryArn}${ci.projectArns.length ? `; required CI ${ci.projectArns.join(', ')}` : ''}`
  const state = await roleState(run, name)
  const changes = []
  let blocked = null
  if (!state) {
    changes.push({
      action: 'create',
      target: `IAM role ${name}`,
      detail:
        "trusted by the installation's Foundation ApiRoleArn and WorkerRoleArn only, with a generated external ID",
    })
    changes.push({ action: 'put-policy', target: `IAM role ${name} policy ${SOURCE_POLICY}`, detail: scope })
  } else {
    const principals = foundationPrincipals(installation)
    if (principals && !trustedExternalId(state.trust, principals))
      blocked = {
        category: 'source_role_mismatch',
        message: `role ${name} exists but its trust policy does not name exactly the installation's two roles with an external ID; fix or rename it (--role-name)`,
      }
    else if (canonical(state.inline) !== canonical(desired)) {
      if (state.ours)
        changes.push({
          action: 'put-policy',
          target: `IAM role ${name} policy ${SOURCE_POLICY}`,
          detail: scope,
        })
      else
        blocked = {
          category: 'source_role_mismatch',
          message: `role ${name} exists without the setup tag and its ${SOURCE_POLICY} policy differs; the skill does not change a role it did not create`,
        }
    }
  }
  if (blocked) run.remain('source_role', blocked.message)
  if (!run.confirm(changes, blocked)) {
    if (state && !changes.length && !blocked) run.reuse(`IAM role ${name}`)
    return
  }
  if (!changes.length) {
    run.reuse(`IAM role ${name}`)
    return
  }
  const principals = foundationPrincipals(installation)
  if (!principals)
    throw new SetupError(
      'installation_missing',
      'the Foundation stack has no ApiRoleArn and WorkerRoleArn outputs yet; install first'
    )
  if (!state) {
    const externalId = randomBytes(16).toString('hex')
    await withSecretFile(run.io, JSON.stringify(trustPolicy(principals, externalId)), (path) =>
      run.aws('iam', 'create-role', [
        '--role-name',
        name,
        '--assume-role-policy-document',
        `file://${path}`,
        '--description',
        `Milo source delegation for CodeCommit repository ${facts.name}`,
        '--tags',
        `Key=${TAG.Key},Value=${TAG.Value}`,
      ])
    )
    run.change('create', `IAM role ${name}`, changes[0].detail)
  }
  await run.aws('iam', 'put-role-policy', [
    '--role-name',
    name,
    '--policy-name',
    SOURCE_POLICY,
    '--policy-document',
    JSON.stringify(desired),
  ])
  run.change('put-policy', `IAM role ${name} policy ${SOURCE_POLICY}`, scope)
}
