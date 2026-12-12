import { render, screen, waitFor, within } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { toast } from "@/lib/toast";
import { ProfileConfig } from "@/components/DesktopProfiles";
import en from "@/i18n/locales/en.json";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/plugin-dialog", () => ({ open: vi.fn() }));
vi.mock("@/lib/toast", () => ({ toast: { error: vi.fn() } }));
vi.mock("@/components/shell/AppGlyph", () => ({ AppGlyph: () => null }));

const source = {
  id: "src",
  name: "Research",
  root: "C:/P/src",
  options: {
    mode: "route",
    provider: "p1",
    members: ["p1", "p2"],
    hidden: false,
    gateway: "",
    restart: "ask",
  },
};
let handlers: Record<string, (args: any) => unknown>;
const call = (cmd: string) =>
  vi.mocked(invoke).mock.calls.filter(([c]) => c === cmd);

beforeEach(() => {
  // Radix Select expects these DOM APIs, which jsdom lacks.
  Element.prototype.scrollIntoView = vi.fn();
  Element.prototype.hasPointerCapture = vi.fn(() => false);
  Element.prototype.releasePointerCapture = vi.fn();
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Windows");
  handlers = {
    desktop_profiles: () => [source],
    get_desktop_ssh_gateway: () => null,
    save_desktop_profile: () => "new-id",
    set_instance: () => true,
    delete_desktop_profile: () => undefined,
    set_desktop_ssh_gateway: () => undefined,
    test_desktop_ssh_gateway: () => undefined,
  };
  vi.mocked(invoke).mockImplementation(async (cmd, args) => {
    const h = handlers[cmd];
    if (!h) return undefined;
    const out = h(args);
    if (out instanceof Error) throw out;
    return out;
  });
  render(
    <QueryClientProvider client={new QueryClient()}>
      <ProfileConfig />
    </QueryClientProvider>,
  );
});
afterEach(() => vi.clearAllMocks());

const button = (re: RegExp) => screen.findByRole("button", { name: re });

it("copies provider, mode and restart policy (not accounts) into a new profile", async () => {
  await userEvent.click(await button(/instances\.clone|Clone/));
  const dialog = await screen.findByRole("dialog");
  await userEvent.type(
    within(dialog).getByRole("textbox", { name: /name|Name/ }),
    "Copy",
  );
  await userEvent.click(
    within(dialog).getByRole("combobox", { name: /copyFrom|Copy settings/ }),
  );
  await userEvent.click(
    await screen.findByRole("option", { name: "Research" }),
  );
  await userEvent.click(
    within(dialog).getByRole("button", { name: /common\.save|Save/ }),
  );
  await waitFor(() => expect(call("set_instance")).toHaveLength(1));
  expect(call("save_desktop_profile")[0][1]).toMatchObject({
    id: null,
    name: "Copy",
  });
  expect(call("set_instance")[0][1]).toEqual({
    id: "new-id",
    options: source.options,
    moveBy: 0,
  });
});

it("creates an empty profile when nothing is selected to copy", async () => {
  await userEvent.click(await button(/instances\.clone|Clone/));
  const dialog = await screen.findByRole("dialog");
  await userEvent.type(
    within(dialog).getByRole("textbox", { name: /name|Name/ }),
    "Empty",
  );
  await userEvent.click(
    within(dialog).getByRole("button", { name: /common\.save|Save/ }),
  );
  await waitFor(() => expect(call("save_desktop_profile")).toHaveLength(1));
  expect(call("set_instance")).toHaveLength(0);
});

async function openDelete() {
  await userEvent.click(await button(/instances\.manage|Manage/));
  await userEvent.click(await button(/instances\.delete$|Delete data/));
  const dialogs = await screen.findAllByRole("dialog");
  return dialogs[dialogs.length - 1];
}

it("only enables permanent deletion once the exact name is typed", async () => {
  const dialog = await openDelete();
  const confirm = within(dialog).getByRole("button", {
    name: /deleteConfirm|Delete permanently/,
  });
  expect((confirm as HTMLButtonElement).disabled).toBe(true);
  await userEvent.type(within(dialog).getByRole("textbox"), "Resear");
  expect((confirm as HTMLButtonElement).disabled).toBe(true);
  await userEvent.type(within(dialog).getByRole("textbox"), "ch");
  expect((confirm as HTMLButtonElement).disabled).toBe(false);
  await userEvent.click(confirm);
  await waitFor(() =>
    expect(call("delete_desktop_profile")[0][1]).toEqual({
      id: "src",
      confirm: "Research",
    }),
  );
});

it("cancelling the delete dialog deletes nothing", async () => {
  const dialog = await openDelete();
  await userEvent.click(
    within(dialog).getByRole("button", { name: /common\.cancel|Cancel/ }),
  );
  expect(call("delete_desktop_profile")).toHaveLength(0);
});

it("keeps the profile and explains when the backend refuses (not a CC Switch folder)", async () => {
  handlers.delete_desktop_profile = () => new Error("refused");
  const dialog = await openDelete();
  await userEvent.type(within(dialog).getByRole("textbox"), "Research");
  await userEvent.click(
    within(dialog).getByRole("button", {
      name: /deleteConfirm|Delete permanently/,
    }),
  );
  await waitFor(() => expect(toast.error).toHaveBeenCalledTimes(1));
  expect(screen.getAllByRole("dialog").length).toBeGreaterThan(0);
});

it("unlink never deletes files", async () => {
  await userEvent.click(await button(/instances\.manage|Manage/));
  await userEvent.click(await button(/instances\.unlink|Unlink/));
  await waitFor(() =>
    expect(call("save_desktop_profile")[0][1]).toMatchObject({
      id: "src",
      remove: true,
    }),
  );
  expect(call("delete_desktop_profile")).toHaveLength(0);
});

it("restarts a profile on request from the manage dialog", async () => {
  await userEvent.click(await button(/instances\.manage|Manage/));
  await userEvent.click(await button(/instances\.restart$|^Restart$/));
  expect(call("request_instance_restart")[0][1]).toEqual({ id: "src" });
});

const field = () =>
  screen.findByRole("textbox", { name: /instances\.ssh|SSH gateway/ });

it("tests the SSH gateway and reports success", async () => {
  await userEvent.type(await field(), "https://gw.example.com");
  await userEvent.click(await button(/sshTest|Test connection/));
  expect(call("test_desktop_ssh_gateway")[0][1]).toEqual({
    url: "https://gw.example.com",
  });
  expect(await screen.findByRole("status")).toBeTruthy();
});

it.each(["dns", "refused", "tls", "timeout", "credentials", "not_https"])(
  "shows a specific message for the %s failure",
  async (code) => {
    handlers.test_desktop_ssh_gateway = () => Promise.reject(code);
    await userEvent.type(await field(), "https://gw.example.com");
    await userEvent.click(await button(/sshTest|Test connection/));
    const status = await screen.findByRole("status");
    const text = (en.instances.sshError as Record<string, string>)[code];
    expect([text, `instances.sshError.${code}`]).toContain(status.textContent);
  },
);

it("saves, and clears, the SSH gateway; invalid input is rejected by the backend", async () => {
  await userEvent.type(await field(), "https://gw.example.com");
  await userEvent.click(await button(/sshSave|^Save$/));
  await waitFor(() =>
    expect(call("set_desktop_ssh_gateway")[0][1]).toEqual({
      url: "https://gw.example.com",
    }),
  );
  handlers.set_desktop_ssh_gateway = () => Promise.reject("not_https");
  await userEvent.clear(await field());
  await userEvent.type(await field(), "http://x");
  await userEvent.click(await button(/sshSave|^Save$/));
  await waitFor(() => expect(toast.error).toHaveBeenCalledTimes(1));
});
