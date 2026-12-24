/** The limits of one commit the provider takes that the work's analysis splits a change by. */
export interface ProviderLimits {
  /** At most this many changed files in one commit. */
  commitFiles: number
}

export const CODECOMMIT_ORIGIN = /^https:\/\/codecommit\.([a-z]{2}(?:-[a-z]+)+-\d)\.amazonaws\.com$/
export const ROLE_ARN = /^arn:aws(?:-[a-z]+)*:iam::\d{12}:role\/[\w+=,.@/-]{1,512}$/
/**
 * A role delegation's external ID. It is a secret, kept out of every model input and screen by redaction,
 * which only recognizes values of at least eight characters; a shorter one could not be kept out, so it is
 * refused before any provider call.
 */
export const EXTERNAL_ID = /^[\w+=,.@:/-]{8,1224}$/
