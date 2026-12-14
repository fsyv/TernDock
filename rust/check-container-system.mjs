import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { randomBytes } from "node:crypto";
import { writeFile } from "node:fs/promises";
import { createServer } from "node:http";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { promisify } from "node:util";
import originalDocker from "../test-support/bridges/systemManager/dockerOps.cjs";
import originalContainers from "../domain/systemManager/containerRuntime.shared.cjs";

const run = promisify(execFile);
const containerId = "8f1080000001";
const imageId = "3b2300000002";
const dockerName = "container-fixture";
const podmanName = "podman-fixture";
const context = "fixture's cluster";
const namespace = "fixture-space";
const podName = "pod-fixture";
const json = JSON.stringify;
const dockerList = [
  "Container inventory",
  json({ ID: containerId, Names: dockerName, Image: "fixture/web:stable", State: "running",
    Status: "Up 1 minute", CreatedAt: "2026-05-10", Ports: "0.0.0.0:8080-8082->80-82/tcp, [::]:8080->80/tcp, 53/udp" }),
  json({ ID: "8f1080000010", Names: "idle-fixture", Image: "fixture/worker:latest", State: "exited" }),
].join("\n");
const podmanList = json([{
  Id: containerId, Names: ["/" + podmanName], Image: "fixture/worker:v2", State: "running",
  Ports: [{ host_ip: "::", host_port: 8443, container_port: 443, protocol: "tcp", range: 2 }],
}]);
const images = json([{
  Id: "sha256:" + imageId, Names: ["registry.fixture:5000/fixture/web:stable", "fixture/web:dev"],
  Size: 65536, Created: 1770000000, RepoDigests: ["fixture/web@sha256:0000"],
}]);
const stats = json([{
  ID: containerId, Name: dockerName, CPU: 1.25, MemUsage: 4096, MemLimit: 65536,
  MemPerc: "6.25%", PIDs: 3, Network: { eth0: { RxBytes: 2048, TxBytes: 1024 }, eth1: { RxBytes: 1024, TxBytes: 2048 } },
  BlockInput: 1024, BlockOutput: 2048,
}]);
const containerInspect = json([{
  Id: containerId, Name: "/" + dockerName, State: { Running: true, Status: "running" },
  Config: { Image: "fixture/web:stable", Env: ["MODE=fixture"], Labels: { fixture: "yes" } },
  HostConfig: { RestartPolicy: { Name: "unless-stopped" } }, Mounts: [], NetworkSettings: { Ports: {} },
}]);
const imageInspect = json([{
  Id: "sha256:" + imageId, RepoTags: ["fixture/web:stable"], Architecture: "amd64", Os: "linux",
  Config: { Env: ["MODE=fixture"], WorkingDir: "/app", User: "irrelevant-fixture-field" },
}]);
const kubeconfig = json({
  "current-context": context,
  contexts: [{ name: context, context: { namespace, user: "synthetic-fixture-user" } }, { name: "blocked", context: {} }],
  users: [{ name: "synthetic-fixture-user", user: { token: "synthetic-fixture-token" } }],
});
const namespaces = json({ items: [namespace, "default"].map((name) => ({ metadata: { name } })) });
const pods = json({
  items: [{
    metadata: { uid: "fixture-pod-uid", name: podName, namespace,
      annotations: { "kubectl.kubernetes.io/default-container": "main" } },
    spec: { nodeName: "fixture-node", containers: [{ name: "sidecar" }, { name: "main" }] },
    status: { phase: "Running", podIP: "10.0.0.9", containerStatuses: [
      { name: "main", ready: true, restartCount: 1, state: { running: {} } },
      { name: "sidecar", ready: false, restartCount: 2, state: { waiting: { reason: "CrashLoopBackOff" } } },
    ] },
  }],
});

export function containerFixture(command, channel, observations, uiConnection) {
  const wrapper = "exec sh -c '";
  if (!command.startsWith(wrapper) || !command.endsWith("'")) return false;
  const body = command.slice(wrapper.length, -1).replaceAll("'\\''", "'");
  if (!body.startsWith("exec '")) return false;
  const argv = [...body.slice(5).matchAll(/'((?:[^']|'\\'')*)'/g)].map((item) => item[1].replaceAll("'\\''", "'"));
  const [binary, operation] = argv;
  if (!["docker", "podman", "nerdctl", "kubectl", "sudo"].includes(binary)) return false;
  observations.commands.push(argv);
  const finish = (stdout = "", code = 0, stderr = "") => {
    if (stdout) channel.write(stdout + "\n");
    if (stderr) channel.stderr.write(stderr + "\n");
    channel.exit(code);
    channel.end();
  };
  if (binary === "docker") {
    if (operation === "ps") finish(dockerList);
    else if (operation === "images") finish(images);
    else if (operation === "stats") finish(stats);
    else if (operation === "inspect") finish(containerInspect);
    else if (operation === "image" && argv[2] === "inspect") finish(imageInspect);
    else if (operation === "kill") finish("", 1, "Permission denied to signal fixture container");
    else finish("fixture action");
  } else if (binary === "podman") {
    if (operation === "ps" && uiConnection) finish(podmanList);
    else if (operation === "ps") finish("", 1, "permission denied connecting to /run/podman/podman.sock");
    else finish(images);
  } else if (binary === "sudo") {
    if (operation === "-n") finish("", 1, "sudo: a password is required");
    else {
      let input = "";
      channel.on("data", (data) => { input += data.toString("utf8"); });
      channel.on("end", () => {
        observations.sudoInput = input;
        if (input === "fixture-sudo-密码\n") finish(podmanList);
        else finish("", 1, "Fixture authentication failed");
      });
    }
  } else if (binary === "nerdctl") {
    if (uiConnection && operation === "ps") finish(dockerList.replace(dockerName, "nerdctl-fixture"));
    else if (uiConnection) finish(images);
    else finish("", 1, "rootless containerd unavailable: XDG_RUNTIME_DIR is unset");
  } else if (operation === "config") {
    finish(kubeconfig);
  } else if (argv.includes("blocked")) {
    finish("", 1, "Error from server (Forbidden): namespaces are forbidden");
  } else if (argv.includes("offline")) {
    finish("", 1, "Unable to connect to the server: connection refused");
  } else if (argv.includes("namespaces")) {
    finish(namespaces);
  } else if (argv.includes("pods")) {
    finish(pods);
  } else {
    finish("fixture pod deleted");
  }
  return true;
}

export async function checkContainerBridge(invoke, sessionId, observations) {
  const { parseDockerContainers, parseDockerImages, parseDockerStats } = originalDocker;
  const { parseKubeconfigContexts, parseNamespaceList, parseKubectlPodList } = originalContainers;
  const call = (name, options = {}) => invoke(name, { ...options, sessionId });
  assert.deepEqual(await invoke("listDockerContainers", sessionId), { success: true, containers: parseDockerContainers(dockerList) });
  assert.deepEqual(await invoke("listDockerContainers", sessionId, "podman"), { success: true, containers: parseDockerContainers(podmanList) });
  assert.deepEqual(await invoke("listDockerContainers", sessionId, "nerdctl"), { success: false, errorCode: "nerdctlUnreachable" });
  assert.equal(observations.sudoInput, "fixture-sudo-密码\n");
  assert(observations.commands.every((args) => !args.join().includes("fixture-sudo-密码")));
  assert.deepEqual(await invoke("listDockerImages", sessionId), { success: true, images: parseDockerImages(images) });
  assert.deepEqual(await call("getDockerStats", { ids: [containerId] }), { success: true, stats: parseDockerStats(stats) });
  const inspect = await call("dockerInspect", { containerId });
  assert.equal(inspect.inspect.name, "/" + dockerName);
  assert.deepEqual(inspect.inspect.env, ["MODE=fixture"]);
  const image = await call("dockerImageInspect", { imageId: "sha256:" + imageId });
  assert.deepEqual(image.inspect.config, { env: ["MODE=fixture"], workingDir: "/app" });
  const actions = [
    ["dockerAction", { containerId, action: "rename", newName: "new-fixture" }, ["docker", "rename", "--", containerId, "new-fixture"]],
    ["dockerImageAction", { action: "pull", imageRef: "fixture/web:stable" }, ["docker", "pull", "--", "fixture/web:stable"]],
    ["dockerImageAction", { action: "tag", imageId: "sha256:" + imageId, repository: "fixture/web" }, ["docker", "tag", "--", imageId, "fixture/web:latest"]],
    ["dockerImageAction", { action: "rm", repository: "fixture/web", tag: "stable", force: true }, ["docker", "rmi", "--", "fixture/web:stable"]],
    ["dockerImageAction", { action: "prune", all: true }, ["docker", "image", "prune", "-a", "-f"]],
  ];
  for (const [name, options, expected] of actions) {
    const result = await call(name, options);
    assert.equal(result.success, true, result.error);
    assert.deepEqual(observations.commands.at(-1), expected);
  }
  assert.deepEqual(await call("dockerAction", { containerId, action: "kill" }), {
    success: false, error: "Permission denied to signal fixture container",
  });
  assert.deepEqual(observations.commands.at(-1), ["docker", "kill", containerId]);

  const kube = (options) => call("kubectl", options);
  assert.deepEqual(await kube({ op: "contexts" }), { success: true, ...parseKubeconfigContexts(kubeconfig) });
  assert.deepEqual(await kube({ op: "namespaces", context }), { success: true, namespaces: parseNamespaceList(namespaces) });
  assert.deepEqual(await kube({ op: "pods", context, namespace }), { success: true, pods: parseKubectlPodList(pods) });
  assert.deepEqual(observations.commands.at(-1), ["kubectl", "--context", context, "-n", namespace, "get", "pods", "-o", "json"]);
  assert.match((await kube({ op: "namespaces", context: "blocked" })).error, /Forbidden/);
  assert.deepEqual(await kube({ op: "pods", context: "offline" }), { success: false, errorCode: "clusterUnreachable" });
  const previous = observations.commands.length;
  assert.equal((await kube({ op: "pods", context: "bad\ncontext" })).success, false);
  assert.equal(observations.commands.length, previous);
  assert.deepEqual(await kube({ op: "delete", context, namespace, pod: podName }), { success: true });
  assert.deepEqual(observations.commands.at(-1), ["kubectl", "--context", context, "-n", namespace, "delete", "pod", "--wait=false", "--", podName]);
  console.log("Container and Kubernetes commands over SSH matched Electron's parser results, preserved argument boundaries, and verified runtime failure and sudo handling.");
}

export async function prepareLocalKube(profile) {
  const requests = [];
  const env = { KUBECONFIG: path.join(profile, "fixture-kubeconfig.json"), KUBECACHEDIR: path.join(profile, "fixture-kube-cache") };
  const podPath = "/api/v1/namespaces/" + namespace + "/pods";
  const pod = { ...JSON.parse(pods).items[0], kind: "Pod", apiVersion: "v1" };
  const resources = [["namespaces", "Namespace", false], ["pods", "Pod", true]].map(([name, kind, namespaced]) => ({
    name, kind, namespaced, verbs: ["get", "list", "delete"],
  }));
  const get = new Map([
    ["/api", { kind: "APIVersions", versions: ["v1"] }],
    ["/apis", { kind: "APIGroupList", apiVersion: "v1", groups: [] }],
    ["/api/v1", { kind: "APIResourceList", apiVersion: "v1", groupVersion: "v1", resources }],
    ["/api/v1/namespaces", { kind: "NamespaceList", apiVersion: "v1", ...JSON.parse(namespaces) }],
    [podPath, { kind: "PodList", apiVersion: "v1", items: [pod] }],
    [podPath + "/" + podName, pod],
  ]);
  const server = createServer((request, response) => {
    const route = new URL(request.url, "http://127.0.0.1").pathname;
    requests.push([request.method, route]);
    const body = request.method === "GET" ? get.get(route)
      : request.method === "DELETE" && route === podPath + "/" + podName
        ? { kind: "Status", apiVersion: "v1", status: "Success", code: 200 }
        : null;
    response.writeHead(body ? 200 : 404, { "Content-Type": "application/json" });
    response.end(json(body || { kind: "Status", apiVersion: "v1", status: "Failure", reason: "NotFound", code: 404 }));
  });
  await new Promise((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  try {
    await writeFile(env.KUBECONFIG, json({
      kind: "Config", apiVersion: "v1", "current-context": context,
      clusters: [{ name: "fixture", cluster: { server: "http://127.0.0.1:" + server.address().port } }],
      contexts: [{ name: context, context: { namespace, cluster: "fixture", user: "fixture" } }],
      users: [{ name: "fixture", user: {} }],
    }));
  } catch (error) {
    server.close();
    throw error;
  }
  return { env, requests, deleteRoute: podPath + "/" + podName, close: () => server.close() };
}

export async function checkLocalDocker(invoke, kubeFixture) {
  const docker = async (...args) => (await run("docker", args, { timeout: 30000, windowsHide: true })).stdout.trim();
  assert.equal(await docker("context", "show"), "desktop-linux", "The local integration check requires Docker Desktop");
  const image = "catthehacker/ubuntu:act-latest";
  const originalImageId = await docker("image", "inspect", "--format", "{{.Id}}", image);
  const name = "netcatty-rust-container-" + randomBytes(6).toString("hex");
  const alias = name + ":fixture";
  const sessionId = name;
  let id;
  let tagged = false;
  let sessionStarted = false;
  try {
    id = await docker("create", "--name", name, "--network", "none", "--stop-timeout", "1", "--entrypoint", "sleep", image, "300");
    await invoke("startLocalSession", { sessionId });
    sessionStarted = true;
    const success = async (method, ...args) => {
      const result = await invoke(method, ...args);
      assert.equal(result.success, true, result.error || method);
      return result;
    };
    const call = (method, options) => success(method, { ...options, sessionId });
    const listing = () => success("listDockerContainers", sessionId, "docker");
    const row = () => listing().then(({ containers }) => containers.find((item) => item.id && id.startsWith(item.id)));
    assert.equal((await row()).name, name);
    const act = (action, newName) => call("dockerAction", { containerId: id, action, newName });
    await act("start");
    assert.equal((await row()).state, "running");
    const { stats: liveStats } = await call("getDockerStats", { ids: [id] });
    assert(liveStats.some(({ id: candidate, name: rowName }) => rowName === name && id.startsWith(candidate)));
    assert.equal((await call("dockerInspect", { containerId: id })).inspect.name, "/" + name);
    await act("pause");
    assert.equal((await row()).state, "paused");
    await act("unpause");
    await act("rename", name + "-renamed");
    assert.equal((await row()).name, name + "-renamed");
    await act("restart");
    await act("stop");
    assert.equal((await row()).state, "exited");
    const action = (options) => call("dockerImageAction", options);
    assert.equal((await call("dockerImageInspect", { imageId: originalImageId })).inspect.id, originalImageId);
    await action({ action: "tag", imageId: originalImageId, repository: name, tag: "fixture" });
    tagged = true;
    assert((await success("listDockerImages", sessionId)).images.some(({ repository, tag }) => repository + ":" + tag === alias));
    await action({ action: "rm", repository: name, tag: "fixture" });
    tagged = false;
    assert.equal(await docker("image", "inspect", "--format", "{{.Id}}", image), originalImageId);
    await act("rm");
    assert.equal(await row(), undefined);
    id = undefined;
    console.log("Real Docker Desktop passed local list, inspect, stats, container lifecycle, image tag, and single-tag removal.");
    if (kubeFixture) {
      const kube = (options) => call("kubectl", options);
      assert.deepEqual((await kube({ op: "contexts" })).contexts, [{ name: context, namespace, current: true }]);
      assert.deepEqual((await kube({ op: "namespaces", context })).namespaces, [namespace, "default"]);
      assert.deepEqual((await kube({ op: "pods", context, namespace })).pods, originalContainers.parseKubectlPodList(pods));
      await kube({ op: "delete", context, namespace, pod: podName });
      assert(kubeFixture.requests.some(([method, route]) => method === "DELETE" && route === kubeFixture.deleteRoute));
      console.log("Installed kubectl passed config, namespace and pod queries, and a scoped delete against an isolated loopback API.");
    }
  } finally {
    if (id) await docker("rm", "-f", id).catch(() => {});
    if (tagged) await docker("image", "rm", alias).catch(() => {});
    if (sessionStarted) await invoke("closeSession", sessionId);
  }
}

async function waitFor(read, label) {
  const deadline = Date.now() + 12000;
  while (Date.now() < deadline) {
    if (await read()) return;
    await delay(80);
  }
  throw new Error("Missing original container control or data " + label);
}

export async function checkContainerUi(evaluate) {
  const click = (selector, label) => waitFor(() => evaluate(
    "(() => { const el = [...document.querySelectorAll(" + json(selector) + ")].find(el => el.getClientRects().length && "
      + label + ".test(el.getAttribute('aria-label') || el.textContent.trim())); el?.click(); return Boolean(el); })()"
  ), String(label));
  const visibleText = (section, value) => waitFor(() => evaluate(
    "[...document.querySelectorAll(" + json('[data-section="' + section + '"]') + ")].some(el => el.getClientRects().length && el.innerText.includes("
      + json(value) + "))"
  ), section + " " + value);
  const system = await evaluate("Boolean(document.querySelector('[data-section=system-manager-tabs]')?.getClientRects().length)");
  if (!system) await click("button[aria-label]", /^(System|系统|系統)$/i);
  await click('[role="tab"]', /^Docker$/i);
  await visibleText("docker-containers", dockerName);
  await click('[data-section="docker-containers"] [role="button"]', /container-fixture/);
  await visibleText("docker-inspect", containerId);
  await click('[data-section="system-manager-docker"] button', /^(Images|镜像|映像)$/i);
  await visibleText("docker-images", "fixture/web");
  await click('[data-section="system-manager-docker"] button', /^(Containers|容器)$/i);
  const switcher = '[data-section="container-runtime-switcher"]';
  const select = async (option) => {
    await waitFor(() => evaluate(
      "(() => { const el = document.querySelector(" + json(switcher) + "); if (!el?.getClientRects().length) return false;"
      + " el.focus(); el.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); return true; })()"
    ), "runtime switcher");
    await waitFor(() => evaluate(
      "(() => { const el = [...document.querySelectorAll('[role=option]')].find(el => el.getClientRects().length && "
        + option + ".test(el.textContent.trim())); if (!el) return false; el.focus();"
        + " el.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true })); return true; })()"
    ), String(option));
  };
  await select(/^Podman$/);
  await visibleText("docker-containers", podmanName);
  await select(/^nerdctl$/i);
  await visibleText("docker-containers", "nerdctl-fixture");
  await select(/^Kubernetes$/);
  await visibleText("k8s-context-select", context);
  await visibleText("k8s-namespace-select", namespace);
  await visibleText("kubernetes-pods", podName);
  console.log("The original Docker sidebar displayed container details, image rows, Podman, nerdctl, and Kubernetes context, namespace, and pod selection.");
}
