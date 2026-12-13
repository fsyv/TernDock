import { generateFixtureIdentity } from "./fixture-ssh-identity.mjs";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createConnection, createServer } from "node:net";
import { setTimeout as delay } from "node:timers/promises";
import ssh2 from "ssh2";
import { bytes, listen, relay } from "./check-ssh-route.mjs";
import { checkLocalSystemManager, checkSystemManager, checkSystemManagerUi, systemFixture } from "./check-system-manager.mjs";
import { checkRemoteHandoff } from "./check-handoff.mjs";
import { checkContainerBridge, checkContainerUi, checkLocalDocker, containerFixture } from "./check-container-system.mjs";
import { acceleratorFixture, checkAcceleratorBridge, checkAcceleratorUi, checkLocalAccelerators } from "./check-accelerators.mjs";

const localhost = "127.0.0.1";
const gpu = "55 512 2048 Fixture GPU ;; 0\tFixture GPU\t55\t512\t2048";
const disk = "DISKS:/:12:48:25:fs=ext4:/dev/nvme0n1p1,/mnt/data:20:64:31:fs=xfs:/dev/nvme0n1p2";
const macStats = "CPU:38|CORES:8|MEMINFO:16000 4000 0 2000 4096 4000|DISKS:/:80:100:80:apfs:/dev/disk1|NET:en0:12000:48000|HOST:mac-fixture|OS:macOS Fixture|KERNEL:25.1.0|UPTIME:700|LOAD:0.5 1.0 1.5";

async function eventually(read, label, timeout = 8000) {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const result = await read();
    if (result) return result;
    await delay(60);
  }
  throw new Error(`Timed out waiting for ${label}`);
}

export async function checkMonitor(evaluate, { testSystem, connectHandoff, testContainers, testAccelerators, kubeFixture } = {}) {
  const clients = new Set();
  const peers = new Set();
  const commands = [];
  const counts = { ssh: 0, shells: 0, probes: 0, auth: 0 };
  const shellTraffic = new Map();
  const systemObservations = { sudoAttempts: [] };
  const containerObservations = { commands: [] };
  const acceleratorObservations = [];
  function track(socket) {
    peers.add(socket);
    socket.on("error", () => {});
    socket.on("close", () => peers.delete(socket));
    return socket;
  }
  const vnc = createServer((socket) => track(socket).end("RFB 003.008\n"));
  const vncPort = await listen(vnc);
  const rdp = createServer(async (socket) => {
    track(socket);
    try {
      const request = await bytes(socket, 19);
      if (request[0] === 3 && request[5] === 0xe0 && request[11] === 1) {
        socket.end(Buffer.from([3, 0, 0, 19, 14, 0xd0, 0, 0, 0, 0, 0, 2, 0, 8, 0, 2, 0, 0, 0]));
      } else socket.destroy();
    } catch { socket.destroy(); }
  });
  const rdpPort = await listen(rdp);

  const hostKey = generateFixtureIdentity().private;
  const server = new ssh2.Server({ hostKeys: [hostKey], ident: "NetcattyMonitorFixture" }, (client) => {
    counts.ssh++;
    clients.add(client);
    client.on("error", () => {});
    client.on("close", () => clients.delete(client));
    let username;
    let samples = 0;
    client.on("authentication", (context) => {
      counts.auth++;
      if (context.method === "password" && context.password === "monitor-fixture-password") {
        username = context.username;
        context.accept();
      } else context.reject(["password"]);
    });
    client.on("tcpip", (accept, reject, request) => {
      if (request.destIP !== localhost || request.destPort !== vncPort) return reject();
      counts.probes++;
      const socket = track(createConnection({ host: localhost, port: vncPort }));
      socket.once("error", reject);
      socket.once("connect", () => {
        socket.removeListener("error", reject);
        relay(accept(), socket);
      });
    });
    client.on("session", (accept) => {
      const session = accept();
      session.on("pty", (acceptPty) => acceptPty?.());
      session.on("shell", (acceptShell) => {
        const shell = ++counts.shells;
        const channel = acceptShell();
        channel.write("MONITOR_FIXTURE_READY\r\n");
        channel.on("data", (data) => {
          if (connectHandoff) shellTraffic.set(shell, ((shellTraffic.get(shell) ?? "") + data.toString("utf8")).slice(-4096));
          channel.write("MONITOR_TERMINAL_ALIVE\r\n");
        });
      });
      session.on("exec", (acceptExec, reject, { command }) => {
        const size = Buffer.byteLength(command);
        if (size > 9000) return reject();
        const channel = acceptExec();
        const finish = (text) => {
          if (!channel.writable) return;
          channel.write(text + "\n");
          channel.exit(0);
          channel.end();
        };
        const type = command.includes("NC_LATENCY_MARK") ? "sample"
          : command.includes('echo "DISKS:$disks"') ? "disk"
            : command.includes('echo "GPU:$gpustat"') ? "gpu"
              : command.includes("cat /etc/os-release") ? "distro" : "unknown";
        commands.push({ username, type, size, processes: command.includes("procs=$("), gpu: command.includes("gpustat=$(") });
        if (type === "sample") {
          samples++;
          if (username === "monitor-mac") return finish(`NC_LATENCY_MARK|${macStats}`);
          const cpu = `${100 + samples * 100} ${20 + samples * 20}`;
          const core = `${50 + samples * 50}:${10 + samples * 10}`;
          const memory = "MEMINFO:8000 2400 250 350 1024 624";
          const net = `NET:eth0:${2000 * samples}:${3000 * samples}`;
          const device = `DISKIO:${samples};nvme0n1:${200 * samples}:${300 * samples}`;
          const partitions = `PARTITIONIO:${samples};259-1:${50 * samples}:${30 * samples},259-2:${150 * samples}:${270 * samples}`;
          const processes = command.includes("procs=$(") ? "42;2.1;fixture-daemon" : "";
          return finish(`NC_LATENCY_MARK|CPURAW:${cpu}|CORES:2|PERCORERAW:${core},${core}|${memory}|PROCS:${processes}|${net}|${device}|${partitions}|DISKMOUNTS:/:259-1,/mnt/data:259-2|HOST:linux-fixture|OS:Linux Fixture|KERNEL:6.12.0|UPTIME:600|LOAD:1.2 2.4 3.6|GPU:${command.includes("gpustat=$(") ? gpu : ""}`);
        }
        if (type === "disk") return finish(disk);
        if (type === "gpu") return void delay(600).then(() => finish(`GPU:${gpu}`));
        if (type === "distro") return finish('ID=fixture\nPRETTY_NAME="Linux Fixture"');
        if (testContainers && containerFixture(command, channel, containerObservations, username === "monitor-ui")) return;
        if (testAccelerators && acceleratorFixture(command, channel, username, acceleratorObservations)) return;
        if ((testSystem || testContainers || testAccelerators) && systemFixture(command, channel, systemObservations, { testContainers, testAccelerators })) return;
        channel.exit(1);
        channel.end();
      });
    });
  });
  const port = await listen(server);
  const endpoint = { hostname: localhost, port, username: "monitor-linux", password: "monitor-fixture-password", authMethod: "password", verifyHostKeys: false, keepaliveInterval: 5 };
  const invoke = (name, ...args) => evaluate(`window.netcatty.${name}(...${JSON.stringify(args)})`);
  const terminal = "metrics-fixture-terminal";

  try {
    await invoke("startSSHSession", { ...endpoint, sessionId: terminal, sudoAutofillPassword: "fixture-sudo-密码" });
    assert.deepEqual(await invoke("getSessionRemoteInfo", terminal), {
      success: true, remoteSshVersion: "NetcattyMonitorFixture", singleChannelSsh: false,
    });
    const distro = await invoke("getSessionDistroInfo", terminal);
    assert.equal(distro.success, true, distro.error);
    assert.match(distro.stdout, /PRETTY_NAME="Linux Fixture"/);
    const full = await invoke("getServerStats", terminal);
    assert.equal(full.success, true, full.error);
    assert.equal(full.stats.cpu, null);
    assert.equal(full.stats.memUsed, 5000);
    assert.equal(full.stats.swapUsed, 400);
    assert.deepEqual(full.stats.loadAverage, [1.2, 2.4, 3.6]);
    assert.equal(full.stats.diskPercent, 25);
    assert.equal(full.stats.diskReadSpeed, null);
    assert.equal(full.stats.netInterfaces[0].name, "eth0");
    assert.equal(full.stats.latencyMs !== null, true);
    assert.equal(full.stats.responseLatencyMs !== null, true);
    assert.deepEqual(full.stats.topProcesses, [{ pid: "42", memPercent: 2.1, command: "fixture-daemon" }]);
    assert.deepEqual(full.stats.gpus, [{ index: 0, name: "Fixture GPU", utilization: 55, memoryUsed: 512, memoryTotal: 2048 }]);
    assert.equal(counts.ssh, 1);
    if (testSystem) {
      await checkSystemManager(invoke, terminal, systemObservations, { testContainers, testAccelerators });
      await checkLocalSystemManager(invoke, vncPort);
    }
    if (testContainers) {
      await checkContainerBridge(invoke, terminal, containerObservations);
      await checkLocalDocker(invoke, kubeFixture);
    }

    const hosts = [
      { id: "linux", options: endpoint, companionProbes: [{ protocol: "vnc", hostname: localhost, port: vncPort, tunnelViaHostSsh: true }] },
      { id: "mac", options: { ...endpoint, username: "monitor-mac", keepaliveInterval: 0 } },
      { id: "gpu", options: { ...endpoint, username: "monitor-detached" } },
      { id: "vnc", kind: "probe", probe: { protocol: "vnc", hostname: localhost, port: vncPort } },
      { id: "rdp", kind: "probe", probe: { protocol: "rdp", hostname: localhost, port: rdpPort } },
      { id: "unsupported" },
    ];
    const panels = [{ id: "metrics-a", runId: "check-a", interval: 3, hosts },
      { id: "metrics-b", runId: "check-b", interval: 3, hosts: [hosts[0]] }];
    const initial = await invoke("monitorUpdate", panels);
    assert.deepEqual(initial.running, ["metrics-a", "metrics-b"]);
    assert.equal(initial.hostCount, 5);
    assert.equal(initial.hosts.unsupported.status, "unsupported");
    const beforeGpu = await eventually(async () => {
      const snapshot = await invoke("monitorSnapshot");
      return snapshot.hosts.gpu?.status === "live" && snapshot;
    }, "headless GPU host CPU sample");
    assert.equal(beforeGpu.hosts.gpu.stats.gpu, null);
    const ready = await eventually(async () => {
      const snapshot = await invoke("monitorSnapshot");
      return hosts.slice(0, 5).every(({ id }) => snapshot.hosts[id]?.status === "live")
        && snapshot.hosts.gpu.stats.gpu === 55 && snapshot.hosts.linux.companionProbes?.vnc?.bannerVerified && snapshot;
    }, "SSH and remote-desktop monitor samples");
    const stats = ready.hosts.linux.stats;
    assert.equal(stats.cpu, 80);
    assert.deepEqual(stats.cpuPerCore, [80, 80]);
    assert.equal(stats.diskReadSpeed, 102400);
    assert.equal(stats.diskWriteSpeed, 153600);
    assert.equal(stats.disks[0].diskReadSpeed, 25600);
    assert.equal(stats.disks[1].diskWriteSpeed, 138240);
    assert(stats.netRxSpeed > 0 && stats.networkReady);
    assert.equal(ready.hosts.mac.stats.cpu, 38);
    assert.equal(ready.hosts.mac.stats.disks[0].capacityKey, "apfs:/dev/disk1");
    assert.equal(ready.hosts.mac.stats.diskReadSpeed, null);
    assert.equal(ready.hosts.mac.stats.latencyMs, null);
    assert.equal(ready.hosts.mac.stats.memUsed, 10000);
    assert.equal(ready.hosts.rdp.probe.bannerVerified, true);
    assert.equal(ready.hosts.vnc.probe.bannerDetail, "RFB 3.8");
    assert.equal(counts.probes, 1);
    assert.equal(counts.ssh, 3, "the monitor reused one terminal transport and opened two headless connections");
    assert.equal(counts.shells, 1);
    assert(commands.some(({ username, type, processes }) => username === "monitor-detached" && type === "sample" && !processes));
    assert(commands.every(({ size }) => size <= 9000));

    const after = Object.fromEntries(Object.entries(ready.hosts).map(([id, host]) => [id, {
      historyId: host.historyId, at: host.points.at(-1)?.at || 0, statsAt: host.statsAt,
    }]));
    const incremental = await invoke("monitorSnapshot", { runtimeId: ready.runtimeId, epoch: ready.epoch, after });
    assert.equal(incremental.historyMode, "append");
    assert.deepEqual(incremental.hosts.linux.points, []);
    assert.equal(Object.hasOwn(incremental.hosts.linux, "stats"), false);
    await invoke("monitorUpdate", [panels[1]]);
    await eventually(() => clients.size === 1, "released unrequested headless connections");
    const retained = await invoke("monitorSnapshot");
    assert.equal(retained.hosts.linux.historyId, ready.hosts.linux.historyId);
    const retimed = await invoke("monitorUpdate", [{ ...panels[1], interval: 5 }]);
    assert(retimed.startedAt[panels[1].id] > retained.startedAt[panels[1].id]);
    assert.equal(retimed.hosts.linux.historyId, ready.hosts.linux.historyId);
    await invoke("monitorStopAll");
    const stopped = await invoke("monitorSnapshot", { runtimeId: ready.runtimeId, epoch: ready.epoch, after });
    assert.equal(stopped.historyMode, "replace");
    assert.equal(stopped.hostCount, 0);
    assert.deepEqual(stopped.running, []);
    assert.equal(clients.size, 1);
    await invoke("writeToSession", terminal, "fixture-input\r");
    assert.equal((await invoke("getSessionRemoteInfo", terminal)).success, true);
    console.log("SSH monitoring passed full Linux and macOS samples, rate deltas, independent GPU polling, incremental history, live terminal reuse, and RDP/VNC heartbeat probes.");
    if (testAccelerators) {
      await checkAcceleratorBridge(invoke, terminal, endpoint, acceleratorObservations);
      await checkLocalAccelerators(invoke);
    }

    const publicKey = ssh2.utils.parseKey(hostKey).getPublicSSH();
    const storedHost = { ...endpoint, username: "monitor-ui", id: "monitor-ui-fixture", label: "Monitor UI Fixture", protocol: "ssh", createdAt: Date.now() };
    const knownHost = { id: "monitor-ui-pinned", hostname: localhost, port, keyType: "ssh-ed25519",
      fingerprint: `SHA256:${createHash("sha256").update(publicKey).digest("base64").replace(/=+$/, "")}`,
      publicKey: `ssh-ed25519 ${publicKey.toString("base64")}`, addedAt: Date.now(),
    };
    await evaluate(`(() => {
      const saved = window.monitorFixtureStorage = {};
      for (const [key, item] of Object.entries(${JSON.stringify({ netcatty_hosts_v1: storedHost, netcatty_known_hosts_v1: knownHost })})) {
        const oldValue = saved[key] = localStorage.getItem(key);
        const newValue = JSON.stringify([...(JSON.parse(oldValue || "[]")), item]);
        localStorage.setItem(key, newValue);
        window.dispatchEvent(new StorageEvent("storage", { key, oldValue, newValue, storageArea: localStorage }));
      }
      [...document.querySelectorAll("button")].find((button) =>
        /^(Hosts|主机|主機)$/i.test(button.getAttribute("aria-label") || button.title || button.textContent.trim())
      )?.click();
    })()`);
    await eventually(() => evaluate(`(() => {
      const host = document.querySelector('[data-host-id="monitor-ui-fixture"]');
      if (!host) return false;
      host.click();
      return true;
    })()`), "original saved host card");
    const hud = await eventually(() => evaluate(`(() => {
      const metric = [...document.querySelectorAll('button[aria-label]')].find((button) =>
        /^(Memory Usage|内存使用|記憶體使用)$/i.test(button.getAttribute('aria-label')) && button.getClientRects().length > 0
      );
      if (!metric || !metric.textContent.includes('4.9/7.8G')) return null;
      return { id: metric.closest('[data-session-id]')?.dataset.sessionId, memory: metric.textContent.trim() };
    })()`), "original terminal status bar memory indicator", 15000);
    assert(hud.id);
    if (testSystem) {
      await checkSystemManagerUi(evaluate);
      console.log("Original System tabs displayed processes, listening ports and services. The bridge matched original parsers and passed process actions, systemd sudo stdin, OSC 7 exit status, and real Windows process and listener discovery.");
    }
    if (testContainers) await checkContainerUi(evaluate);
    if (testAccelerators) await checkAcceleratorUi(evaluate);
    if (connectHandoff) {
      await checkRemoteHandoff(evaluate, connectHandoff, hud.id, counts, (shell) => shellTraffic.get(shell) ?? "");
    }
    await evaluate(`document.querySelector(${JSON.stringify(`[data-tab-id="${hud.id}"] button[aria-label]`)})?.click()`);
    await eventually(async () => (await invoke("getSessionRemoteInfo", hud.id)).success === false, "closed original SSH terminal");
    console.log("The original saved-host workflow displayed the SSH host's measured memory in the terminal status bar.");
  } finally {
    await invoke("monitorStopAll").catch(() => {});
    await invoke("closeSession", terminal).catch(() => {});
    await evaluate(`(() => {
      for (const [key, newValue] of Object.entries(window.monitorFixtureStorage ?? {})) {
        const oldValue = localStorage.getItem(key);
        if (newValue === null) localStorage.removeItem(key);
        else localStorage.setItem(key, newValue);
        window.dispatchEvent(new StorageEvent("storage", { key, oldValue, newValue, storageArea: localStorage }));
      }
    })()`).catch(() => {});
    for (const socket of peers) socket.destroy();
    for (const client of clients) client.end();
    server.close();
    vnc.close();
    rdp.close();
  }
}
