/**
 * The cause a review assigns to each finding. It decides what may change: unclear requirements change the
 * analysis, decisions or scenarios; missing or wrong business knowledge changes the business model or a
 * decision; an ignored instruction, a missing environment or an inefficient procedure changes the profile
 * only through a pattern review; an inaccurate evaluation changes an evaluation case, which the
 * administrator reviews and may archive, so it makes no change candidate; an incidental or unexplained
 * failure changes nothing.
 */
export const FAILURE_CAUSES = [
  'requirement_unclear',
  'knowledge_gap',
  'instruction_ignored',
  'environment_gap',
  'evaluation_inaccurate',
  'workflow_inefficient',
  'incidental',
] as const
export type FailureCause = (typeof FAILURE_CAUSES)[number]
