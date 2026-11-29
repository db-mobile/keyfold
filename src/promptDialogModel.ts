// Questions the backend asks while it connects: the passphrase of an SSH
// key, a password that is not stored, the rounds of a keyboard-interactive
// login (CONCEPT 11, "Connection reach"). The backend sends one with an id
// and waits; the dialog (`PromptDialog.tsx`) answers with the fields in
// order, or with nothing when it is closed. An answer is sent once and
// kept nowhere in the webview.

import { createSignal, onCleanup, onMount } from "solid-js";
import { api, type ConnectPrompt } from "./api";

export function createPromptDialogModel() {
  // a login asks one thing at a time, but a second connection may ask too
  const [queue, setQueue] = createSignal<ConnectPrompt[]>([]);
  const [typed, setTyped] = createSignal<string[]>([]);
  const current = () => queue()[0] ?? null;

  const drop = (id: number) => {
    const first = current()?.id === id;
    setQueue(queue().filter((p) => p.id !== id));
    if (first) setTyped([]);
  };
  const finish = (answers: string[] | null) => {
    const p = current();
    if (!p) return;
    drop(p.id);
    // a question the backend gave up on in the meantime refuses the answer
    api.connectAnswer(p.id, answers).catch(() => {});
  };

  /// The smoke test's stand-in for a user: every field gets this text.
  let autoanswer: string | null = null;

  onMount(async () => {
    const unlisten = await api.onConnectPrompt((p) => {
      if (autoanswer !== null) {
        api.log("info", `autoanswer ${p.title}`);
        api.connectAnswer(p.id, p.fields.map(() => autoanswer!)).catch(() => {});
        return;
      }
      setQueue([...queue(), p]);
    });
    onCleanup(unlisten);
    const unlistenClosed = await api.onConnectPromptClosed(drop);
    onCleanup(unlistenClosed);
    autoanswer = (await api.startupOptions().catch(() => null))?.autoanswer ?? null;
  });

  return {
    /// The question on screen, if any.
    asked: current,
    value: (i: number) => typed()[i] ?? "",
    setValue: (i: number, text: string) => {
      const next = [...typed()];
      next[i] = text;
      setTyped(next);
    },
    inputType: (echo: boolean) => (echo ? "text" : "password"),
    submit: () => {
      const p = current();
      if (p) finish(p.fields.map((_, i) => typed()[i] ?? ""));
    },
    cancel: () => finish(null),
    /// The first field takes the focus.
    focusFirst: (i: number) => (el: HTMLElement) => i === 0 && setTimeout(() => el.focus()),
  };
}
