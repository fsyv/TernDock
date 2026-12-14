import assert from "node:assert/strict";
import { EventEmitter } from "node:events";
import { setTimeout as delay } from "node:timers/promises";
import originalSystem from "../test-support/bridges/systemManagerBridge.cjs";
import originalPorts from "../test-support/bridges/systemManager/portOps.cjs";
import originalServices from "../test-support/bridges/systemManager/serviceOps.cjs";

const processes = [
  "100 1 runner Ss 1.3 2.4 1200 2422 12:45 /usr/bin/system-fixture --名称",
  "411 1 root R 97.6m 10% 3 7% /sbin/ubusd",
  "401 nobody 2452 S /bin/busybox",
].join("\n");

const services = `__NC_SERVICES_BEGIN__
__NC_SYSTEM__
fixture.service loaded active running Fixture system service
● broken.service loaded failed failed Fixture failed service
__NC_USER__
fixture.service loaded inactive dead Shadowed user service
player.service loaded active running Fixture user service
__NC_SERVICES_END__`;

const ports = `__NC_PORTS_BEGIN__
__NC_SS__
tcp LISTEN 0 128 0.0.0.0:8080 0.0.0.0:* users:(("app",pid=11,fd=3),("app",pid=12,fd=4))
tcp6 LISTEN 0 128 [::]:22 [::]:* users:(("ssh",pid=22,fd=1))
udp UNCONN 0 0 10.0.0.5:68 10.0.0.1:67 users:(("dhclient",pid=7,fd=1))
__NC_NETSTAT__
tcp6 0 0 *.22 *.* LISTEN
tcp6 0 0 fe80::1%lo0.443 *.* LISTEN
udp 0 0 0.0.0.0:5353 0.0.0.0:* 456/avahi daemon
__NC_LSOF__
sshd 22 root 3u IPv6 0x1 0t0 TCP *:22 (LISTEN)
__NC_PORTS_END__`;

export function systemFixture(command, channel, observations, { testContainers, testAccelerators } = {}) {
  const finish = (stdout, code = 0, stderr = "") => {
    if (stdout) channel.write(stdout + "\n");
    if (stderr) channel.stderr.write(stderr + "\n");
    channel.exit(code);
    channel.end();
  };
  if (command.includes("__NC_OS__=")) {
    const runtimes = testContainers ? "\n__NC_DOCKER__=1\n__NC_PODMAN__=1\n__NC_NERDCTL__=1\n__NC_KUBECTL__=1" : "";
    const hardware = testAccelerators ? "\n__NC_NVIDIA_SMI__=1\n__NC_NPU_SMI__=1" : "";
    finish("__NC_OS__=Linux\n__NC_SS__=1\n__NC_SYSTEMCTL__=1\nstartup banner echoes __NC_NVIDIA_SMI__=1" + runtimes + hardware);
  } else if (command.includes("ps -eo pid=")) {
    finish(processes);
  } else if (command.includes("__NC_SERVICES_BEGIN__")) {
    finish(services);
  } else if (command.includes("__NC_PORTS_BEGIN__")) {
    finish(ports);
  } else if (command.includes("NC_RUST_OSC7_FIXTURE")) {
    finish("osc7 stdout", 4, "osc7 stderr");
  } else if (command.includes("kill -s CONT 100")) {
    finish("", 3, "Fixture process is unavailable");
  } else if (command.includes("renice 5 -p 100")) {
    finish("");
  } else if (command.includes("systemctl --user start")) {
    finish("");
  } else if (command.includes("systemctl restart")) {
    observations.sudoAttempts.push(command);
    if (command.includes("sudo -S")) {
      let stdin = "";
      channel.on("data", (data) => { stdin += data.toString("utf8"); });
      channel.on("end", () => {
        observations.sudoInput = stdin;
        if (stdin === "fixture-sudo-密码\n") finish("");
        else finish("", 1, "Fixture authentication failed");
      });
    } else if (command.includes("sudo -n")) {
      finish("", 1, "sudo: a password is required");
    } else {
      finish("", 1, "Interactive authentication required");
    }
  } else {
    return false;
  }
  return true;
}

export async function checkSystemManager(invoke, id, observations, { testContainers = false, testAccelerators = false } = {}) {
  const original = originalSystem.createSystemManagerBridge({ process, getSessions: () => new Map([[id, {
    type: "ssh",
    conn: { exec(_command, callback) {
      const stream = new EventEmitter();
      stream.stderr = new EventEmitter();
      callback(null, stream);
      queueMicrotask(() => {
        stream.emit("data", processes);
        stream.emit("close", 0);
      });
    } },
  }]]) });
  const capability = await invoke("probeSystemCapabilities", id);
  assert.equal(capability.success, true, capability.error);
  assert.deepEqual({ ...capability.capabilities, probedAt: 0 }, {
    targetOs: "linux", hasTmux: false, hasDocker: testContainers, hasPodman: testContainers,
    hasNerdctl: testContainers, hasKubectl: testContainers, hasNvidiaSmi: testAccelerators, hasNpuSmi: testAccelerators,
    hasSs: true, hasNetstat: false, hasLsof: false, hasSystemctl: true, probedAt: 0,
  });
  const expected = await original.listProcesses(null, { sessionId: id });
  assert.equal(expected.processes.length, 3);
  assert.deepEqual(await invoke("listSystemProcesses", id), expected);
  const portResult = await invoke("listListeningPorts", id);
  assert.deepEqual(portResult, {
    success: true, ports: originalPorts.createPortOpsApi({}).parseListeningPorts(ports),
  });
  assert.equal(portResult.ports.length, 5);
  assert.deepEqual(await invoke("listSystemServices", id), {
    success: true, units: originalServices.parseServiceList(services),
  });
  assert.deepEqual(await invoke("signalSystemProcess", { sessionId: id, pid: 100, signal: "cont" }), {
    success: false, error: "Fixture process is unavailable", code: 3,
  });
  assert.deepEqual(await invoke("signalSystemProcess", { sessionId: id, pid: 100, nice: 5 }), { success: true, code: 0 });
  assert.equal((await invoke("signalSystemProcess", { sessionId: id, pid: 0, nice: 5 })).success, false);
  assert.deepEqual(await invoke("setupOsc7Tracking", id, "NC_RUST_OSC7_FIXTURE"), {
    success: false, code: 4, stdout: "osc7 stdout\n", stderr: "osc7 stderr\n", error: "osc7 stderr",
  });
  assert.equal((await invoke("systemServiceAction", { sessionId: id, unitName: "fixture.service", action: "restart" })).success, true);
  assert.equal(observations.sudoAttempts.length, 3);
  assert(observations.sudoAttempts.every((command) => !command.includes("fixture-sudo")));
  assert.equal(observations.sudoInput, "fixture-sudo-密码\n");
  assert.equal((await invoke("systemServiceAction", { sessionId: id, unitName: "player.service", action: "start", scope: "user" })).success, true);
  assert.equal((await invoke("systemServiceAction", { sessionId: id, unitName: "fixture.service; echo fixture", action: "start" })).success, false);
  assert.equal((await invoke("probeSystemCapabilities", "missing-system-fixture")).success, false);
}

export async function checkLocalSystemManager(invoke, listenerPort) {
  const id = "windows-system-manager-fixture";
  try {
    await invoke("startLocalSession", { sessionId: id });
    const probe = await invoke("probeSystemCapabilities", id);
    assert.equal(probe.success, true, probe.error);
    assert.equal(probe.capabilities.targetOs, "win32");
    assert.equal(probe.capabilities.hasNetstat, true);
    const processList = await invoke("listSystemProcesses", id);
    assert.equal(processList.success, true, processList.error);
    assert(processList.processes.some(({ pid }) => pid === process.pid));
    const listening = await invoke("listListeningPorts", id);
    assert.equal(listening.success, true, listening.error);
    assert(listening.ports.some(({ port, protocol, pid }) => port === listenerPort && protocol === "tcp" && pid === process.pid));
  } finally {
    await invoke("closeSession", id).catch(() => {});
  }
}

export async function checkSystemManagerUi(evaluate) {
  const click = async (control) => {
    const until = Date.now() + 8000;
    while (Date.now() < until) {
      if (await evaluate(`(() => {
        const button = [...document.querySelectorAll(${JSON.stringify(control.selector)})].find((element) =>
          ${control.name}.test(element.getAttribute('aria-label') || element.textContent.trim()) && element.getClientRects().length > 0
        );
        button?.click();
        return Boolean(button);
      })()`)) return;
      await delay(75);
    }
    throw new Error(`Missing original System control ${control.name}`);
  };
  await click({ selector: "button[aria-label]", name: /^(System|系统|系統)$/i });
  const panels = [
    [/^(Processes|进程|行程)$/i, "system-fixture"],
    [/^(Ports|端口|連接埠)$/i, "8080"],
    [/^(Services|服务|服務)$/i, "broken.service"],
  ];
  for (const [name, marker] of panels) {
    await click({ selector: '[role="tab"]', name });
    const until = Date.now() + 8000;
    while (Date.now() < until && !await evaluate(`document.body.innerText.includes(${JSON.stringify(marker)})`)) {
      await delay(75);
    }
    assert(await evaluate(`document.body.innerText.includes(${JSON.stringify(marker)})`), `Missing original system row ${marker}`);
  }
}
