// The part of the preferences that asks the backend: the SSH hosts whose
// key the user accepted, and forgetting one. The markup is in
// `Preferences.tsx`; appearance needs no model, it lives in `ui/theme.ts`.

import { createSignal, onMount } from "solid-js";
import { api, type TrustedHost } from "./api";

export function createPreferencesModel() {
  const [hosts, setHosts] = createSignal<TrustedHost[]>([]);
  const [error, setError] = createSignal<string | null>(null);

  const reload = async () => {
    try {
      setHosts(await api.sshKnownHosts());
      setError(null);
    } catch (e) {
      setError(String(e));
    }
  };
  onMount(reload);

  return {
    hosts,
    error,
    none: () => hosts().length === 0,
    /// Port 22 is not worth showing.
    where: (h: TrustedHost) => (h.port === 22 ? h.host : `${h.host}:${h.port}`),
    forget: async (h: TrustedHost) => {
      try {
        await api.sshForget(h.host, h.port);
        await reload();
      } catch (e) {
        // the list stays as it is, with the reason under it
        setError(String(e));
      }
    },
  };
}
