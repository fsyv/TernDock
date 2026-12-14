// Isolate the blocking confirmation from the test driver, as in a WebView.
require("tsx/cjs");
const { parentPort, workerData } = require("node:worker_threads");
const React = require("react");
const { act, create } = require("react-test-renderer");
const { useAppStartupEffects } = require("../useAppStartupEffects.ts");
const { sftpTransferCenterStore } = require("../../state/sftpTransferCenterStore.ts");
const { netcattyBridge } = require("../../../infrastructure/services/netcattyBridge.ts");
const { createTauriWindow } = require("./tauriWindow.cjs");
const signal = new Int32Array(workerData.signal);
let resumes = 0;
global.IS_REACT_ACT_ENVIRONMENT = true;
global.window = {
  confirm() {
    parentPort.postMessage({ type: "prompt" });
    Atomics.wait(signal, 0, 0, 10000);
    return workerData.accept;
  },
};
sftpTransferCenterStore.getSnapshot = () => ({ tasks: [{ id: "held-prompt", status: "transferring" }] });
sftpTransferCenterStore.pause = async () => {};
sftpTransferCenterStore.resume = async () => { resumes++; };
const { api, emit } = createTauriWindow((command, args) => {
  parentPort.postMessage({ type: "reply", command, ...args });
});
netcattyBridge.get = () => ({
  onCheckDirtyEditors(callback) {
    return api.onCheckDirtyEditors((request) => {
      void callback(request).then(() => parentPort.postMessage({ type: "done", resumes }));
    });
  },
  reportDirtyEditorsResult: api.reportDirtyEditorsResult,
});
function Probe() {
  useAppStartupEffects({ enabled: false, updateState: {}, sessions: [], hosts: [], keys: [], identities: [], knownHosts: [], proxyProfiles: [], groupConfigs: [], workspaces: [], portForwardingRules: [], t: (key) => key });
  return null;
}
parentPort.on("message", request => emit("netcatty:query-dirty-editors", request));
void act(async () => { create(React.createElement(Probe)); })
  .then(() => parentPort.postMessage({ type: "ready" }));
