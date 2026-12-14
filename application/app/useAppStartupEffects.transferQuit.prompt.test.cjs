const test = require("node:test");
const assert = require("node:assert/strict");
const { randomUUID } = require("node:crypto");
const { EventEmitter, once } = require("node:events");
const { Worker } = require("node:worker_threads");
const { setTimeout: delay } = require("node:timers/promises");

for (const accept of [false, true]) {
  test(`Tauri confirmation held beyond deadline: late ${accept ? "Accept" : "Cancel"} refuses close`, { timeout: 20000 }, async (t) => {
    const signal = new Int32Array(new SharedArrayBuffer(4));
    const worker = new Worker(require.resolve("./__fixtures__/transferQuitRenderer.cjs"), {
      workerData: { accept, signal: signal.buffer },
    });
    const events = new EventEmitter();
    const replies = [];
    const release = () => { Atomics.store(signal, 0, 1); Atomics.notify(signal, 0); };
    t.after(async () => { release(); await worker.terminate(); });
    worker.on("message", message => {
      if (message.type === "reply") replies.push(message);
      else events.emit(message.type, message);
    });
    worker.on("error", error => events.emit("error", error));
    await once(events, "ready");
    const requestId = randomUUID();
    const deadline = Date.now() + 5000;
    const prompt = once(events, "prompt");
    worker.postMessage({ requestId, deadline });
    await prompt;
    await delay(Math.max(0, deadline - Date.now()) + 20);
    const envelope = { type: "reply", command: "editor_window_reply", kind: "dirty" };
    const payload = { requestId, hasDirty: true, reason: "transfers" };
    assert.deepEqual(replies, [{ ...envelope, payload: { ...payload, pending: true } }]);
    const done = once(events, "done");
    release();
    const [completed] = await done;
    assert.equal(completed.resumes, 1);
    assert.equal(replies.length, 2);
    assert.deepEqual(replies[1], { ...envelope, payload });
  });
}
