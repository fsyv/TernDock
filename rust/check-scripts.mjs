import assert from "node:assert/strict";
import { readFile, stat } from "node:fs/promises";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { randomUUID } from "node:crypto";
import original from "../test-support/scripts/scriptCodegen.cjs";

const encode = JSON.stringify;
const psArg = value => "'" + value.replaceAll("'", "''") + "'";

export async function checkScripts(evaluate, eventually, profile) {
  const call = (method, ...args) => evaluate(`window.netcatty[${encode(method)}](...${encode(args)})`);
  const id = await call("startLocalSession", { cols: 100, rows: 28 });
  const readyMarker = "NETCATTY_SCRIPT_SHELL_READY";
  await evaluate(`(() => {
    const id = ${encode(id)};
    window.scriptFixtureOutput = "";
    window.releaseScriptOutput = window.netcatty.onSessionData(id, data => {
      window.netcatty.ackSessionFlow(id, data.length);
      if (data.includes("\\x1b[6n")) window.netcatty.writeToSession(id, "\\x1b[1;1R");
      window.scriptFixtureOutput = (window.scriptFixtureOutput + data).slice(-16384);
    }, { replayBacklog: true });
    return true;
  })()`);
  const file = join(profile, "script-output.txt");
  const log = join(profile, "script-capture.log");
  const resultMarker = "NETCATTY_NATIVE_SCRIPT_OK";
  const waitRun = async (runId, wanted) => eventually(async () => (await call("scriptGetRuns", id)).find(run => run.runId === runId),
    (run) => run?.status === wanted || run?.status === "failed", `script ${runId} to reach ${wanted}`);

  try {
    await call("writeToSession", id, "Write-Output ('NETCATTY_SCRIPT_' + 'SHELL_READY')\r");
    await eventually(
      () => evaluate(`window.scriptFixtureOutput.includes(${encode(readyMarker)})`),
      Boolean,
      "PowerShell startup and first command",
      15000,
    );
    assert.deepEqual(await call("scriptRecordingStart", id), { ok: true });
    const steps = [{ type: "send", value: "Write-Output '录制命令'" }, { type: "waitForPrompt", timeoutMs: 1200 },
      { type: "send", value: "fixture-sensitive-text", sensitive: true }];
    for (const step of steps) assert.deepEqual(await call("scriptRecordingAppendStep", id, step), { ok: true });
    const recording = await call("scriptRecordingStop", id);
    const timestamp = recording.code.split("\n")[1].slice("// Recorded on ".length);
    assert.equal(recording.code, original.stepsToJavaScript(recording.steps, timestamp));
    assert(!recording.code.includes("fixture-sensitive-text"));
    assert.deepEqual(await call("scriptRecordingStop", id), { steps: [], code: "" });

    const command = `Write-Output ('NETCATTY_NATIVE_' + 'SCRIPT_OK'); Set-Content -LiteralPath ${psArg(file)} -Value '脚本已执行' -Encoding utf8`;
    const source = `
      if (typeof process !== "undefined" || typeof window !== "undefined" || typeof eval !== "undefined") throw new Error("Guest boundary leaked");
      await nct.session.startLog(${encode(log)});
      nct.progress.start("Saving a local fixture", 2);
      await nct.screen.sendLine(${encode(command)});
      const match = await nct.screen.waitForRegex(/NETCATTY_NATIVE_SCRIPT_OK/, 4000);
      if (match !== ${encode(resultMarker)}) throw new Error("Screen output did not match");
      nct.progress.step("Saved");
      nct.log("verified terminal output");
      nct.progress.done();
      await nct.session.stopLog();
    `;
    const completed = await call("scriptRun", { content: source, sessionId: id, returnWhenQueued: true, sessionMeta: { name: "Script acceptance" } });
    const run = await waitRun(completed.runId, "completed");
    assert.equal(run.status, "completed", run.error);
    assert.equal(run.progressCurrent, 2);
    assert(run.logs.some(entry => entry.message === "verified terminal output"));
    await eventually(() => readFile(file, "utf8").catch(() => ""), text => text.trim() === "脚本已执行", "file written by PowerShell script");
    assert((await readFile(log, "utf8")).includes(resultMarker));

    const prevented = join(profile, "observer-must-not-write.txt");
    const observed = await call("scriptRun", { sessionId: id, permissionMode: "observer",
      content: `await nct.screen.sendLine(${encode(`Set-Content -LiteralPath ${psArg(prevented)} -Value no`)});` });
    assert.match((await waitRun(observed.runId, "failed")).error, /observer mode/);
    await assert.rejects(stat(prevented), { code: "ENOENT" });

    const pauseId = "fixture-pause-" + randomUUID();
    await call("scriptRun", { runId: pauseId, returnWhenQueued: true, sessionId: id, content: "await nct.sleep(350); await nct.sleep(100);" });
    assert.deepEqual(await call("scriptPause", pauseId), { ok: true });
    await delay(550);
    assert.equal((await waitRun(pauseId, "paused")).status, "paused");
    assert.deepEqual(await call("scriptResume", pauseId), { ok: true });
    assert.equal((await waitRun(pauseId, "completed")).status, "completed");

    const stopId = "fixture-stop-" + randomUUID();
    await call("scriptRun", { runId: stopId, returnWhenQueued: true, sessionId: id, content: "await nct.sleep(30000);" });
    assert.deepEqual(await call("scriptStop", stopId), { ok: true });
    assert.match((await waitRun(stopId, "failed")).error, /Stopped by user/);
    console.log("Windows recorded the original script format, ran it against PowerShell, matched output and captured logs, and passed observer, pause, resume and stop checks.");
  } finally {
    await call("closeSession", id).catch(() => {});
    await evaluate("window.releaseScriptOutput?.()").catch(() => {});
  }
}
