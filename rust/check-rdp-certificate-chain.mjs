import assert from "node:assert/strict";
import { execFile } from "node:child_process";
import { X509Certificate } from "node:crypto";
import { once } from "node:events";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import net from "node:net";
import { tmpdir } from "node:os";
import path from "node:path";
import tls from "node:tls";
import { promisify } from "node:util";
import cleanPath from "../test-support/bridges/rdpCleanPathProxy.cjs";

const execute = promisify(execFile);
const hostname = "127.0.0.1";
const x224 = Buffer.from([3, 0, 0, 19, 14, 224, 0, 0, 0, 0, 0, 1, 0, 8, 0, 1, 0, 0, 0]);
const confirm = Buffer.from([3, 0, 0, 19, 14, 208, 0, 0, 0, 0, 0, 2, 0, 8, 0, 1, 0, 0, 0]);

async function certificates(directory) {
  const openssl = args => execute("openssl", args, { cwd: directory, windowsHide: true, timeout: 15000 });
  await writeFile(path.join(directory, "openssl.cnf"), "[req]\ndistinguished_name=dn\n[dn]\n");
  await openssl(["req", "-x509", "-config", "openssl.cnf", "-newkey", "rsa:2048", "-nodes", "-days", "1",
    "-subj", "/CN=Netcatty fixture root", "-addext", "basicConstraints=critical,CA:TRUE",
    "-keyout", "root.key", "-out", "root.pem"]);
  for (const [name, issuer, purpose] of [
    ["issuer", "root", "basicConstraints=critical,CA:TRUE,pathlen:0\nkeyUsage=critical,keyCertSign,cRLSign"],
    ["server", "issuer", "basicConstraints=CA:FALSE\nextendedKeyUsage=serverAuth\nsubjectAltName=IP:127.0.0.1"],
  ]) {
    await openssl(["req", "-new", "-config", "openssl.cnf", "-newkey", "rsa:2048", "-nodes",
      "-subj", "/CN=Netcatty fixture " + name, "-keyout", name + ".key", "-out", name + ".csr"]);
    await writeFile(path.join(directory, name + ".ext"), purpose + "\n");
    await openssl(["x509", "-req", "-days", "1", "-sha256", "-in", name + ".csr", "-CA", issuer + ".pem",
      "-CAkey", issuer + ".key", "-CAcreateserial", "-extfile", name + ".ext", "-out", name + ".pem"]);
  }
  const chain = await Promise.all(["server", "issuer", "root"].map(name => readFile(path.join(directory, name + ".pem"))));
  return { key: await readFile(path.join(directory, "server.key")), chain };
}

export async function checkPresentedRdpChain({ start, open }) {
  const directory = await mkdtemp(path.join(tmpdir(), "netcatty-rdp-chain-"));
  const clients = new Set();
  let server;
  try {
    const { key, chain } = await certificates(directory);
    const endpoint = tls.createServer({ key, cert: Buffer.concat(chain) }, stream => stream.resume());
    server = net.createServer(socket => {
      clients.add(socket);
      socket.on("close", () => clients.delete(socket));
      socket.on("error", () => {});
      socket.once("data", () => {
        socket.write(confirm);
        endpoint.emit("connection", socket);
      });
    });
    server.listen(0, hostname);
    await once(server, "listening");
    const port = server.address().port;
    const raw = net.connect(port, hostname);
    await once(raw, "connect");
    raw.write(x224);
    await once(raw, "data");
    const reference = tls.connect({ socket: raw, rejectUnauthorized: false });
    await once(reference, "secureConnect");
    const expected = cleanPath.extractPeerCertInfo(reference);
    reference.destroy();
    assert.deepEqual(expected.certChainDer, chain.map(pem => new X509Certificate(pem).raw));

    const socket = open(await start("fixture-presented-chain", { port, knownCertFingerprints: [expected.fingerprintSha256] }));
    await once(socket, "open");
    const response = once(socket, "message", { signal: AbortSignal.timeout(10000) });
    socket.send(cleanPath.encodeRDCleanPathRequest({ destination: hostname + ":" + port, x224ConnectionPdu: x224, proxyAuth: "fixture" }));
    const [frame] = await response;
    const pdu = cleanPath.decodeRDCleanPathPdu(frame);
    assert.deepEqual(pdu.serverCertChain, expected.certChainDer);
    socket.close();
    console.log("Windows RDP returned the same leaf, intermediate and root bytes and order as the original TLS bridge.");
  } finally {
    for (const client of clients) client.destroy();
    if (server?.listening) await new Promise(resolve => server.close(resolve));
    await rm(directory, { recursive: true, force: true });
  }
}
