/** What Milo counted for one head; a merge needs `approvers.length` at least the tier's required count. */
export interface ApprovalCount {
  headSha: string
  required: number
  /** Members whose approval counts, one per member. */
  approvers: string[]
  /**
   * Eligible reviewers Milo may request: active, current members, not a commit author, and not the requester
   * unless solo operation applies.
   */
  eligible: string[]
  /** Human commits whose author Milo could not attribute to a reviewer or a provider user. */
  unattributed: string[]
  reasons: string[]
  /**
   * Whether the project's solo operation applied to this count, and why; present only while it is on. It is shown,
   * never a reason that holds a merge by itself. Absent means it was off and the requester's approval did not count.
   */
  soloOperation?: SoloOperationCount
}

/** How the project's solo operation, while on, took part in one count. */
export interface SoloOperationCount {
  /** Whether the requester's own approval of the head could count as one qualified approval. */
  applies: boolean
  reason: string
}
