'use strict';

// Stable error mapping shared by the public API and the CLI shim.
//
// The native layer encodes errors as "<code><US><retryable><US><message>", where
// <US> is the ASCII unit separator (0x1f). That keeps a machine-readable code and
// the human message without asking napi to subclass a JavaScript Error.

const SEPARATOR = '\x1f';
const CODE_PATTERN = /^E_[A-Z][A-Z0-9_]*$/;

class ReyinError extends Error {
  /**
   * @param {string} code stable error code
   * @param {string} message human-readable message
   * @param {boolean} retryable whether the same call can succeed later
   * @param {{ cause?: unknown }} [options]
   */
  constructor(code, message, retryable, options) {
    super(message, options);
    this.name = 'ReyinError';
    this.code = code;
    this.retryable = retryable;
  }
}

/**
 * Turn anything thrown by the native layer into a ReyinError.
 * @param {unknown} error
 * @returns {ReyinError}
 */
function toReyinError(error) {
  if (error instanceof ReyinError) {
    return error;
  }
  const raw =
    error && typeof error.message === 'string' ? error.message : String(error);
  const first = raw.indexOf(SEPARATOR);
  const second = first === -1 ? -1 : raw.indexOf(SEPARATOR, first + 1);
  if (first > 0 && second > first) {
    const code = raw.slice(0, first);
    const retryable = raw.slice(first + 1, second);
    if (
      CODE_PATTERN.test(code) &&
      (retryable === 'true' || retryable === 'false')
    ) {
      return new ReyinError(code, raw.slice(second + 1), retryable === 'true', {
        cause: error,
      });
    }
  }
  return new ReyinError('E_INTERNAL', raw, false, { cause: error });
}

/** Run a synchronous native call and map its errors. */
function runSync(call) {
  try {
    return call();
  } catch (error) {
    throw toReyinError(error);
  }
}

/** Run an asynchronous native call and map its errors. */
async function runAsync(call) {
  try {
    return await call();
  } catch (error) {
    throw toReyinError(error);
  }
}

module.exports = { ReyinError, runAsync, runSync, toReyinError };
