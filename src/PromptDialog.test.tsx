// The dialog that answers a question of the backend while it connects.

import { describe, expect, it } from "vitest";
import { render, screen, waitFor, within } from "@solidjs/testing-library";
import userEvent from "@testing-library/user-event";
import PromptDialog from "./PromptDialog";
import { fakeApi } from "./test/fakeApi";

function host() {
  const api = fakeApi({ connectAnswer: () => Promise.resolve(), startupOptions: () => Promise.reject(new Error("not the app")) });
  const user = userEvent.setup();
  render(() => <PromptDialog />);
  return { api, user };
}

const passphrase = { id: 7, title: "Passphrase for ~/.ssh/id_ed25519", instructions: "", fields: [{ label: "Passphrase", echo: false }] };

describe("a question of a login", () => {
  it("is answered with what was typed, once", async () => {
    const { api, user } = host();
    await waitFor(() => expect(api.listeners("onConnectPrompt")).toBe(1));
    expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument();

    api.emit("onConnectPrompt", passphrase);
    const dialog = await screen.findByRole("alertdialog");
    expect(within(dialog).getByRole("heading", { name: "Passphrase for ~/.ssh/id_ed25519" })).toBeInTheDocument();
    const field = within(dialog).getByLabelText("Passphrase");
    expect(field).toHaveAttribute("type", "password");
    await waitFor(() => expect(field).toHaveFocus());
    await user.type(field, "correct horse{Enter}");

    expect(api.connectAnswer).toHaveBeenCalledExactlyOnceWith(7, ["correct horse"]);
    await waitFor(() => expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument());
  });

  it("shows what a server asks, field by field, and can be declined", async () => {
    const { api, user } = host();
    await waitFor(() => expect(api.listeners("onConnectPrompt")).toBe(1));
    api.emit("onConnectPrompt", {
      id: 3,
      title: "Log in to ops@bastion:22",
      instructions: "Enter the code from your token.",
      fields: [
        { label: "User code", echo: true },
        { label: "One-time code", echo: false },
      ],
    });
    const dialog = await screen.findByRole("alertdialog");
    expect(within(dialog).getByText("Enter the code from your token.")).toBeInTheDocument();
    expect(within(dialog).getByLabelText("User code")).toHaveAttribute("type", "text");
    await user.type(within(dialog).getByLabelText("User code"), "ops");
    await user.type(within(dialog).getByLabelText("One-time code"), "123456");
    await user.click(within(dialog).getByRole("button", { name: "Continue" }));
    expect(api.connectAnswer).toHaveBeenLastCalledWith(3, ["ops", "123456"]);

    // the next question starts empty; closing it declines
    api.emit("onConnectPrompt", { ...passphrase, id: 4 });
    const next = await screen.findByRole("alertdialog");
    expect(within(next).getByLabelText("Passphrase")).toHaveValue("");
    await user.click(within(next).getByRole("button", { name: "Cancel" }));
    expect(api.connectAnswer).toHaveBeenLastCalledWith(4, null);
  });

  it("goes away when the backend stops waiting", async () => {
    const { api } = host();
    await waitFor(() => expect(api.listeners("onConnectPromptClosed")).toBe(1));
    api.emit("onConnectPrompt", passphrase);
    await screen.findByRole("alertdialog");
    api.emit("onConnectPromptClosed", 7);
    await waitFor(() => expect(screen.queryByRole("alertdialog")).not.toBeInTheDocument());
    expect(api.connectAnswer).not.toHaveBeenCalled();
  });
});
