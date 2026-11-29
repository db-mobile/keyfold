// A text field for the path of a file, with a button that opens the
// desktop's file dialog. Markup only: what the button does is the caller's.

import Icon from "./Icon";

export default function PathField(props: {
  label: string;
  value: string;
  placeholder?: string;
  disabled?: boolean;
  /// Shown on hover of the whole field.
  title?: string;
  onInput: (value: string) => void;
  onChoose: () => void;
}) {
  return (
    <div class="path-field grow" classList={{ disabled: props.disabled }} title={props.title}>
      <label class="form-group grow">
        <span class="form-label">{props.label}</span>
        <input class="entry monospace" value={props.value} onInput={(e) => props.onInput(e.currentTarget.value)} placeholder={props.placeholder} disabled={props.disabled} spellcheck={false} />
      </label>
      <button class="button image-button" type="button" onClick={props.onChoose} disabled={props.disabled} aria-label={`Choose the ${props.label.toLowerCase()}`} title="Choose a file">
        <Icon name="more" />
      </button>
    </div>
  );
}
