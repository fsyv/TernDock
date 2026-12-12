import ssh2 from "ssh2";

// Validate the generated key before starting a fixture. Never retry a failed connection.
export function generateFixtureIdentity() {
  for (let attempt = 0; attempt < 4; attempt++) {
    const pair = ssh2.utils.generateKeyPairSync("ed25519");
    if (!(ssh2.utils.parseKey(pair.private) instanceof Error)) return pair;
  }
  throw new Error("ssh2 did not generate a readable OpenSSH fixture key");
}
