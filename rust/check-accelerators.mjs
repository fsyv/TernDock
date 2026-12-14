import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { setTimeout as delay } from "node:timers/promises";
import { promisify } from "node:util";
import original from "../test-support/bridges/systemManager/gpuOps.cjs";

const run = promisify(execFile);
const mixed = [
  "__NC_NVIDIA_DEVICES__",
  "2, GPU-fixture-b, Fixture Compute GPU, [N/A], 4096, 8192, 56, [N/A], 115, [N/A], 550.54",
  "0, GPU-fixture-a, Fixture Display GPU, 52, 2048, 8192, 44.2, 16.5, 110, 34, 550.54",
  "__NC_NVIDIA_PROCESSES__",
  "GPU-fixture-b, 8341, gpu-fixture-task, 1024",
  "__NC_NPU_BEGIN__",
  "__NC_NPU_DEVICE__=6",
  "HBM Total Memory(MB)           : 65536",
  "HBM Usage Rate(%)              : 12.5",
  "Temperature(C)                 : 46",
  "__NC_NPU_DEVICE__=7",
  "Product Name                   : Ascend Fixture",
  "HBM Used Memory(MB)            : 32 / 4096",
  "__NC_NPU_INFO__",
  "| npu-smi 25.2.0               Version: 25.2.0 |",
  "| 6     910B1                  | OK           | 82.3 52 0 / 0 |",
  "| 0     0                      | 0000:01:00.0 | 65 0 / 0 4096 / 65536 |",
  "| 6     0                      | 8123         | npu-fixture-task   | 8192 |",
  "__NC_NPU_PROCS__",
  "| 6 | 0 | 8123 | npu-fixture-task | 8192 |",
  "Device ID: 7 PID: 8234 Name: typed-fixture-task Memory: 32",
  "__NC_NPU_END__",
].join("\n");
const table = [
  "__NC_NPU_BEGIN__",
  "__NC_NPU_INFO__",
  "| npu-smi 24.1.rc2            Version: 24.1.rc2 |",
  "| 6     910B1                 | OK           | 100.8 33 0 / 0 |",
  "| 0                           | 0000:01:00.0 | 0 0 / 0 3384 / 65536 |",
  "| 6     910B1                 | Alarm        | - 35 0 / 0 |",
  "| 1     1                     | 0000:02:00.0 | 75 0 / 0 2048 / 65536 |",
  "| 7     310B4                 | OK           | NA 40 0 / 0 |",
  "| 0     0                     | NA           | 3 8192 / 16384 |",
  "| 8     910B3                 | OK           | 71.8 42 |",
  "| Chip   Phy-ID  Chip-Logic-ID AICore(%) Memory-Usage(MB) HBM-Usage(MB) |",
  "| 8      0       0            12        100 / 32768      2048 / 32768 |",
  "__NC_NPU_PROCS__",
  "| 8 0 6919 legacy-fixture-task 199 |",
  "__NC_NPU_END__",
].join("\n");
const empty = "__NC_ACCEL_BEGIN__";

export function acceleratorFixture(command, channel, username, observations) {
  if (!command.includes("__NC_NVIDIA_DEVICES__") || !command.includes("__NC_NPU_PROCS__")) return false;
  observations.push(command);
  const output = username === "accelerator-table" ? table : username === "accelerator-empty" ? empty : mixed;
  channel.write(output + "\n__NC_ACCEL_END__\n");
  channel.exit(0);
  channel.end();
  return true;
}

export async function checkAcceleratorBridge(invoke, id, endpoint, observations) {
  const compare = async (sessionId, fixture) => {
    const { probedAt, ...reply } = await invoke("listAccelerators", sessionId);
    const { probedAt: expectedAt, ...expected } = original.parseAcceleratorSnapshot(fixture + "\n__NC_ACCEL_END__\n");
    assert.deepEqual(reply, { success: true, ...expected });
    assert(Math.abs(probedAt - expectedAt) < 10000);
  };
  await compare(id, mixed);
  for (const [username, fixture] of [["accelerator-table", table], ["accelerator-empty", empty]]) {
    await invoke("startSSHSession", { ...endpoint, username, sessionId: username });
    try {
      await compare(username, fixture);
    } finally {
      await invoke("closeSession", username);
    }
  }
  assert.equal(observations.length, 3);
  assert(observations.every((command) => command.includes("npu-smi info -l") && command.includes("npu-smi info -m")));
  assert(observations.every((command) => command.includes("--query-compute-apps") && command.includes("--query-gpu")));
  console.log("Accelerator bridge matched the original parser for mixed devices, typed and legacy Ascend data, multiple chips, process deduplication, and empty tools.");
}

export async function checkLocalAccelerators(invoke) {
  const sessionId = "accelerator-local-fixture";
  await invoke("startLocalSession", { sessionId });
  try {
    const { stdout } = await run("nvidia-smi", ["--query-gpu=index,uuid,name,memory.total,driver_version", "--format=csv,noheader,nounits"],
      { timeout: 8000, windowsHide: true });
    const expected = stdout.trim().split(/\r?\n/).map((row) => row.split(",").map((field) => field.trim()));
    assert(expected[0].length === 5);
    const result = await invoke("listAccelerators", sessionId);
    assert.equal(result.success, true, result.error);
    assert(expected.every(([index, uuid, name, memory, driver]) => result.devices.some((device) =>
      device.vendor === "nvidia" && device.index === Number(index) && device.uuid === uuid && device.name === name
      && device.memoryTotalMb === Number(memory) && device.driverVersion === driver)));
    assert(result.devices.some((device) => device.vendor === "nvidia" && Number.isFinite(device.memoryUsedMb)));
    console.log("The Rust desktop collector reported the installed Windows NVIDIA hardware and its VRAM through the original bridge.");
  } finally {
    await invoke("closeSession", sessionId);
  }
}

export async function checkAcceleratorUi(evaluate) {
  const system = await evaluate("Boolean(document.querySelector('[data-section=system-manager-tabs]')?.getClientRects().length)");
  if (!system) {
    assert(await evaluate("(() => { const button = [...document.querySelectorAll('button[aria-label]')].find(el => el.getClientRects().length && /^(System|系统|系統)$/.test(el.getAttribute('aria-label'))); button?.click(); return Boolean(button); })()"));
  }
  const clickGpu = "(() => { const tab = document.querySelector('[role=tab][aria-label=GPU]'); tab?.click(); return Boolean(tab); })()";
  const snapshotVisible = "(() => { const text = document.querySelector('[data-section=system-manager-gpu]')?.innerText || '';"
    + " return ['Fixture Compute GPU', 'Ascend Fixture', '910B1', 'npu-fixture-task', 'gpu-fixture-task', 'PID 8123'].every(value => text.includes(value)); })()";
  const deadline = Date.now() + 12000;
  let selected = false;
  while (Date.now() < deadline) {
    selected ||= await evaluate(clickGpu);
    if (selected && await evaluate(snapshotVisible)) {
      console.log("The original GPU tab displayed NVIDIA and Ascend devices and compute processes from the SSH session.");
      return;
    }
    await delay(80);
  }
  assert.fail("The original GPU tab did not display the expected device and process rows");
}
