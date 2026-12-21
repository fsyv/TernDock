import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, rmdir, unlink, writeFile } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { sshForwardFixture } from "../test-support/plugins/fixtures/sshForwardFixture.cjs";

const cleanups = [];
const after = (cleanup) => cleanups.unshift(cleanup);
const root = await mkdtemp(join(tmpdir(), "netcatty-plugin-host-stream-"));
after(() => rmdir(root));
const sockets = new Set();
const echo = createServer((socket) => {
  sockets.add(socket);
  socket.on("error", () => {});
  socket.once("close", () => sockets.delete(socket));
  socket.pipe(socket);
});
echo.listen(0, "127.0.0.1");
await once(echo, "listening");
after(async () => {
  for (const socket of sockets) socket.destroy();
  await new Promise((resolve) => echo.close(resolve));
});

try {
  const targetPort = echo.address().port;
  const ssh = await sshForwardFixture({ after }, { destinationPort: targetPort });
  const fixturePath = join(root, "fixture.json");
  await writeFile(fixturePath, JSON.stringify({ targetPort, options: ssh.options }));
  after(() => unlink(fixturePath));
  const env = { ...process.env, NETCATTY_TEST_PLUGIN_TUNNEL: fixturePath };
  delete env.NETCATTY_SSH_DEBUG;
  const profile = process.argv.includes("--release") ? ["--release"] : [];
  const test = spawn("cargo", ["test", ...profile, "--manifest-path", "rust/app/Cargo.toml", "--locked",
    "--offline", "--jobs", "3", "approved_plugin_tunnel_forwards_bytes_without_starting_a_session",
    "--", "--ignored"], {
    cwd: new URL("../", import.meta.url), env, stdio: "inherit", windowsHide: true,
  });
  const [status] = await once(test, "exit");
  assert.equal(status, 0);
  assert.equal(ssh.sessions, 0);
  assert.deepEqual(ssh.forwarded, [{ host: "127.0.0.1", port: targetPort }]);
  for (let attempt = 0; ssh.peers.size && attempt < 20; attempt++) await delay(50);
  assert.equal(ssh.peers.size, 0);
  console.log("The native plugin stream used one dedicated SSH channel and closed its transport.");
} finally {
  for (const cleanup of cleanups) await cleanup();
}
