// Appearance: light, dark or the desktop's setting, and the accent colour.
// Environment colours (dev, staging, prod) do not follow the accent.

import { For, Show } from "solid-js";
import { createPreferencesModel } from "./preferencesModel";
import Dialog from "./ui/Dialog";
import Icon from "./ui/Icon";
import { accent, ACCENTS, setAccent, setTheme, theme, type ThemeChoice } from "./ui/theme";

const THEMES: { id: ThemeChoice; label: string }[] = [
  { id: "system", label: "System" },
  { id: "light", label: "Light" },
  { id: "dark", label: "Dark" },
];

export default function Preferences(props: { onClose: () => void }) {
  const m = createPreferencesModel();
  return (
    <Dialog title="Preferences" size="sm" onClose={props.onClose}>
      <p class="list-group-title">Appearance</p>
      <div class="boxed-list">
        <div class="row">
          <div class="row-content">
            <span class="title">Style</span>
          </div>
          <div class="suffix">
            <div class="view-switcher" role="radiogroup" aria-label="Style">
              <For each={THEMES}>
                {(t) => (
                  <button class="view-switcher-btn" classList={{ active: theme() === t.id }} role="radio" aria-checked={theme() === t.id} onClick={() => setTheme(t.id)}>
                    {t.label}
                  </button>
                )}
              </For>
            </div>
          </div>
        </div>
        <div class="row accent-row">
          <div class="row-content">
            <span class="title">Accent colour</span>
          </div>
          <div class="accent-grid" role="radiogroup" aria-label="Accent colour">
            <For each={ACCENTS}>
              {(a) => (
                <button
                  class="accent-btn"
                  classList={{ active: accent() === a.id }}
                  style={{ "--btn-color": a.color }}
                  role="radio"
                  aria-checked={accent() === a.id}
                  aria-label={a.id}
                  title={a.id}
                  onClick={() => setAccent(a.id)}
                />
              )}
            </For>
          </div>
        </div>
      </div>
      <p class="list-group-title">Trusted SSH hosts</p>
      <div class="boxed-list">
        <Show when={m.none()}>
          <div class="row">
            <div class="row-content">
              <span class="subtitle">None yet. A host is added when you accept its key at the first connect.</span>
            </div>
          </div>
        </Show>
        <For each={m.hosts()}>
          {(h) => (
            <div class="row">
              <div class="row-content">
                <span class="title">{m.where(h)}</span>
                <span class="subtitle monospace">{h.fingerprint}</span>
              </div>
              <div class="suffix">
                <button class="button flat image-button" onClick={() => void m.forget(h)} aria-label={`Forget ${m.where(h)}`} title="Forget this host: its key is asked about again at the next connect">
                  <Icon name="trash" />
                </button>
              </div>
            </div>
          )}
        </For>
      </div>
      <Show when={m.error()}>
        <p class="error-text" role="alert">
          {m.error()}
        </p>
      </Show>
    </Dialog>
  );
}
