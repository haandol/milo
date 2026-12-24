import { describe, expect, it } from 'vitest'
import type { ModelCall } from '@milo/core'
import {
  MODEL_CALLS_MAX,
  MODEL_CALL_MESSAGES_MAX,
  MODEL_CHANGED_FILES_MAX,
  MODEL_PATH_MAX,
  runtimeOutputSchema,
  type RuntimeOutput,
} from '@milo/runner'

// How the trusted gateway records model calls, and how the runtime sends them with an output, is tested with the
// Go runtime (server/internal/runtime/modelcalls, server/internal/runtime/gateway and server/internal/runtime/app).
describe('the runtime output contract', () => {
  const call: ModelCall = {
    model: 'fixture-model',
    startedAt: 1,
    durationMs: 2,
    inputTokens: 3,
    outputTokens: null,
    input: [
      { role: 'user', parts: [{ type: 'text', length: 5 }] },
      { role: 'tool', parts: [{ type: 'tool_call_response', id: 'call-0', length: 40, exitCode: 1 }] },
    ],
    output: [
      {
        role: 'assistant',
        parts: [
          {
            type: 'tool_call',
            id: null,
            name: 'apply_patch',
            length: 120,
            files: [{ path: 'src/a.ts', change: 'update', movedTo: 'src/b.ts', added: 3, removed: 1 }],
            omittedFiles: 2,
          },
        ],
      },
    ],
    failed: false,
  }
  const file = (path: string) => ({ path, change: 'update', added: 1, removed: 0 })
  const patch = (files: unknown[]) => ({
    role: 'assistant',
    parts: [{ type: 'tool_call', id: null, name: 'apply_patch', length: 10, files }],
  })
  const output: RuntimeOutput = {
    version: 1,
    workId: 'work-001',
    inputDigest: 'a'.repeat(64),
    revision: 'b'.repeat(40),
    activeMs: 10,
    terminated: true,
    result: null,
    error: 'cancelled',
  }

  it('accepts bounded model-call metadata with the result, and outputs without them', () => {
    expect(runtimeOutputSchema.safeParse(output).success).toBe(true)
    expect(runtimeOutputSchema.safeParse({ ...output, modelCalls: [call] }).success).toBe(true)
    const bare = { ...call, input: [], output: [], messagesOmitted: true as const }
    expect(runtimeOutputSchema.safeParse({ ...output, modelCalls: [bare, call] }).success).toBe(true)
    const continued = { ...call, earlier: { call: 0, messages: 3 }, dropped: 2 }
    expect(runtimeOutputSchema.safeParse({ ...output, modelCalls: [bare, continued] }).success).toBe(true)
  })

  it('rejects content, reasoning parts, unknown fields and records past their bounds', () => {
    const reasoning = {
      ...call,
      output: [{ role: 'assistant', parts: [{ type: 'reasoning', content: 'plan' }] }],
    }
    for (const modelCalls of [
      [reasoning],
      [{ ...call, reasoning: 'plan' }],
      Array.from({ length: MODEL_CALLS_MAX + 1 }, () => call),
      // Message text, tool arguments and tool answers are never recorded, only their lengths.
      [{ ...call, input: [{ role: 'user', parts: [{ type: 'text', length: 5, content: 'hello' }] }] }],
      [
        {
          ...call,
          output: [
            {
              role: 'assistant',
              parts: [{ type: 'tool_call', id: null, name: 'shell', length: 2, arguments: '{}' }],
            },
          ],
        },
      ],
      [
        {
          ...call,
          input: [
            { role: 'tool', parts: [{ type: 'tool_call_response', id: null, length: 2, response: 'ok' }] },
          ],
        },
      ],
      [{ ...call, input: [{ role: 'user', parts: [{ type: 'text', length: -1 }] }] }],
      [
        {
          ...call,
          output: [patch(Array.from({ length: MODEL_CHANGED_FILES_MAX + 1 }, () => file('src/a.ts')))],
        },
      ],
      [{ ...call, output: [patch([file('p'.repeat(MODEL_PATH_MAX + 1))])] }],
      [{ ...call, output: [patch([file('')])] }],
      [{ ...call, output: [patch([{ ...file('src/a.ts'), change: 'rename' }])] }],
      [{ ...call, input: Array.from({ length: MODEL_CALL_MESSAGES_MAX + 1 }, () => call.input[0]) }],
      // A call marked as without messages carries none.
      [{ ...call, messagesOmitted: true }],
      // A call's earlier messages are in an earlier call of the round.
      [{ ...call, earlier: { call: 0, messages: 1 } }],
      [call, { ...call, earlier: { call: 1, messages: 1 } }],
      [call, { ...call, earlier: { call: 0, messages: 0 } }],
      [{ ...call, dropped: 0 }],
      [{ ...call, input: [], output: [], messagesOmitted: false }],
    ])
      expect(runtimeOutputSchema.safeParse({ ...output, modelCalls }).success).toBe(false)
  })
})
