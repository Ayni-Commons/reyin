'use strict';

const { runAsync, runSync } = require('./errors.js');

// Node 18.20+ (the package engines floor) defines the actual well-known symbol.
const asyncDispose = Symbol.asyncDispose;

/**
 * AsyncIterable over the native event queue.
 *
 * The native queue is pull-based and bounded: `next()` resolves null when the
 * stream ends (manager shut down, job finished or explicit return). A `for await`
 * loop therefore terminates cleanly, and breaking out closes the native queue.
 */
class EventStream {
  #queue;
  #done = false;

  constructor(queue) {
    this.#queue = queue;
  }

  [Symbol.asyncIterator]() {
    return this;
  }

  async next() {
    if (this.#done) {
      return { done: true, value: undefined };
    }
    const event = await runAsync(() => this.#queue.next());
    if (event === null || event === undefined) {
      this.#done = true;
      return { done: true, value: undefined };
    }
    return { done: false, value: event };
  }

  async return() {
    if (!this.#done) {
      this.#done = true;
      runSync(() => this.#queue.close());
    }
    return { done: true, value: undefined };
  }

  async throw(error) {
    await this.return();
    throw error;
  }

  async [asyncDispose]() {
    await this.return();
  }
}

module.exports = { EventStream, asyncDispose };
