// The dialog for a question the backend asks while it connects. Markup
// only; the queue of questions and the answer are in
// `promptDialogModel.ts`.

import { For, Show } from "solid-js";
import { createPromptDialogModel } from "./promptDialogModel";
import Dialog from "./ui/Dialog";

export default function PromptDialog() {
  const m = createPromptDialogModel();
  return (
    <Show when={m.asked()} keyed>
      {(p) => (
        <Dialog
          alert
          title={p.title}
          onClose={m.cancel}
          onEnter={m.submit}
          footer={
            <>
              <button class="btn" onClick={m.cancel}>
                Cancel
              </button>
              <button class="btn btn-primary" onClick={m.submit}>
                Continue
              </button>
            </>
          }
        >
          <Show when={p.instructions.trim()}>
            <p>{p.instructions}</p>
          </Show>
          <For each={p.fields}>
            {(f, i) => (
              <label class="form-group type-to-confirm">
                <span class="form-label">{f.label}</span>
                <input class="entry" type={m.inputType(f.echo)} ref={m.focusFirst(i())} value={m.value(i())} onInput={(e) => m.setValue(i(), e.currentTarget.value)} autocomplete="off" spellcheck={false} />
              </label>
            )}
          </For>
        </Dialog>
      )}
    </Show>
  );
}
