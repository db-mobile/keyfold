// The trusted SSH hosts in the preferences, against a fake backend.

import { render, screen, waitFor, within } from "@solidjs/testing-library";
import userEvent from "@testing-library/user-event";
import { describe, expect, it, vi } from "vitest";
import type { TrustedHost } from "./api";
import Preferences from "./Preferences";
import { fakeApi } from "./test/fakeApi";

function preferences(initial: TrustedHost[]) {
  let hosts = [...initial];
  const api = fakeApi({
    sshKnownHosts: () => Promise.resolve([...hosts]),
    sshForget: vi.fn((host: string, port: number) => {
      hosts = hosts.filter((h) => h.host !== host || h.port !== port);
      return Promise.resolve();
    }),
  });
  const user = userEvent.setup();
  render(() => <Preferences onClose={() => {}} />);
  return { api, user };
}

describe("trusted SSH hosts", () => {
  it("says so when there is none", async () => {
    preferences([]);
    expect(await screen.findByText(/^None yet/)).toBeInTheDocument();
  });

  it("lists the hosts with their fingerprints and forgets one", async () => {
    const { api, user } = preferences([
      { host: "bastion.example", port: 22, fingerprint: "SHA256:aaaa" },
      { host: "gate.example", port: 2222, fingerprint: "SHA256:bbbb" },
    ]);
    const dialog = await screen.findByRole("dialog");
    expect(await within(dialog).findByText("bastion.example")).toBeInTheDocument();
    expect(within(dialog).getByText("gate.example:2222")).toBeInTheDocument();
    expect(within(dialog).getByText("SHA256:bbbb")).toBeInTheDocument();
    expect(within(dialog).queryByText(/^None yet/)).not.toBeInTheDocument();

    await user.click(within(dialog).getByRole("button", { name: "Forget gate.example:2222" }));
    expect(api.sshForget).toHaveBeenCalledExactlyOnceWith("gate.example", 2222);
    await waitFor(() => expect(within(dialog).queryByText("gate.example:2222")).not.toBeInTheDocument());
    expect(within(dialog).getByText("bastion.example")).toBeInTheDocument();
  });

  it("shows why a host could not be forgotten", async () => {
    const { api, user } = preferences([{ host: "bastion.example", port: 22, fingerprint: "SHA256:aaaa" }]);
    api.sshForget.mockRejectedValueOnce("the file is read-only");
    await user.click(await screen.findByRole("button", { name: "Forget bastion.example" }));
    expect(await screen.findByRole("alert")).toHaveTextContent("the file is read-only");
    expect(screen.getByText("bastion.example")).toBeInTheDocument();
  });
});
