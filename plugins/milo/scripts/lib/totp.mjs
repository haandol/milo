// The installation agent's TOTP code: RFC 6238 with HMAC-SHA1, 30-second steps and 6 digits, the only kind
// Cognito accepts, from the base32 secret Cognito generated when the agent's TOTP was registered.
import { createHmac } from 'node:crypto'

export const STEP_MS = 30_000
const ALPHABET = 'ABCDEFGHIJKLMNOPQRSTUVWXYZ234567'

/** The bytes of an RFC 4648 base32 string; null when it is not one. */
function base32(text) {
  let bits = 0
  let value = 0
  const bytes = []
  for (const char of String(text).replace(/=+$/, '').toUpperCase()) {
    const index = ALPHABET.indexOf(char)
    if (index < 0) return null
    value = ((value << 5) | index) & 0xffff
    bits += 5
    if (bits >= 8) {
      bytes.push((value >>> (bits - 8)) & 0xff)
      bits -= 8
    }
  }
  return bytes.length ? Buffer.from(bytes) : null
}

/** The time step a moment falls in. */
export const stepOf = (ms) => Math.floor(ms / STEP_MS)

/**
 * The 6-digit code of `secret` for the step `ms` falls in.
 * @param {string} secret
 * @param {number} ms
 */
export function totp(secret, ms) {
  const key = base32(secret)
  if (!key) throw new Error('not a base32 TOTP secret')
  const counter = Buffer.alloc(8)
  counter.writeBigUInt64BE(BigInt(stepOf(ms)))
  const digest = createHmac('sha1', key).update(counter).digest()
  const offset = digest[digest.length - 1] & 0xf
  return String((digest.readUInt32BE(offset) & 0x7fffffff) % 1_000_000).padStart(6, '0')
}
