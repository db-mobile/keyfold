// The question about an SSH host key that is not on record yet. A connect
// through a bastion stops at such a key and reports it; the user reads
// the fingerprint and decides, the key is recorded, and the connect runs
// again. A chain of jump hosts shows one key per hop.

import { api, type HostKey } from "./api";
import { ask } from "./dialogModel";

const HOST_KEY = "ssh-host-key-unknown ";

/// Development aid: a smoke run through a bastion accepts the key itself.
let autoTrust = false;
export const trustHostKeysUnasked = (on: boolean) => {
  autoTrust = on;
};

/// Run `connect`, asking about each unknown host key it stops at.
export async function trusting<T>(connect: () => Promise<T>): Promise<T> {
  for (let hops = 0; ; hops++) {
    try {
      return await connect();
    } catch (e) {
      const text = String(e);
      const at = text.indexOf(HOST_KEY);
      if (at < 0 || hops >= 8) throw e;
      const key = JSON.parse(text.slice(at + HOST_KEY.length)) as HostKey;
      if (autoTrust) api.log("info", `the smoke run trusts the SSH host key of ${key.host}:${key.port}: ${key.fingerprint}`);
      const ok =
        autoTrust ||
        (await ask({
          title: "Unknown SSH host key",
          body: `The SSH server ${key.host}:${key.port} is not known yet. Its key has the fingerprint\n\n${key.fingerprint}\n\nCompare it with what the server's administrator gave you. Trust it only if they match.`,
          confirm: "Trust and connect",
        }));
      if (!ok) throw new Error(`The SSH host key of ${key.host}:${key.port} was not accepted.`);
      await api.sshTrust(key);
    }
  }
}
