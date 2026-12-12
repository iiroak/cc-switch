import { act, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { toast } from "@/lib/toast";
import { InstanceRestart } from "@/components/InstanceRestart";

vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));
vi.mock("@tauri-apps/api/event", () => ({ listen: vi.fn() }));
vi.mock("@/lib/toast", () => ({ toast: { error: vi.fn() } }));

type Payload = {
  id: string;
  seq: number;
  name: string;
  automatic: boolean;
};
let emit: (p: Payload) => void;
let unlisten: ReturnType<typeof vi.fn>;
let answers: (cmd: string, args: unknown) => Promise<unknown>;

const send = (p: Partial<Payload> = {}) =>
  act(() =>
    emit({ id: "a", seq: 1, name: "Research", automatic: false, ...p }),
  );
const restartButton = () =>
  screen.findByRole("button", { name: /instances\.restart|Restart/ });

beforeEach(() => {
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Windows");
  unlisten = vi.fn();
  vi.mocked(listen).mockImplementation(async (_event, handler) => {
    emit = (payload) =>
      (handler as (e: { payload: Payload }) => void)({ payload });
    return unlisten as never;
  });
  answers = async () => "opened";
  vi.mocked(invoke).mockImplementation((cmd, args) => answers(cmd, args));
  render(<InstanceRestart />);
  return waitFor(() => expect(emit).toBeTypeOf("function"));
});
afterEach(() => vi.restoreAllMocks());

it("cancelling the first dialog never asks the backend to close anything", async () => {
  await send();
  await userEvent.click(
    await screen.findByRole("button", { name: /common\.cancel|Cancel/ }),
  );
  expect(screen.queryByRole("dialog")).toBeNull();
  expect(invoke).not.toHaveBeenCalled();
});

it("answers with the sequence number it was shown", async () => {
  await send({ seq: 4 });
  await userEvent.click(await restartButton());
  expect(invoke).toHaveBeenCalledWith("desktop_restart_answer", {
    id: "a",
    seq: 4,
    force: false,
  });
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

it("consecutive requests for one instance replace each other; others queue", async () => {
  await send({ seq: 1 });
  await send({ seq: 2 });
  await send({ id: "b", seq: 1, name: "Other" });
  await screen.findByText("Research");
  await userEvent.click(await restartButton());
  expect(invoke).toHaveBeenCalledTimes(1);
  expect(invoke).toHaveBeenCalledWith("desktop_restart_answer", {
    id: "a",
    seq: 2,
    force: false,
  });
  // Then the queued instance is shown, not the stale first event.
  expect(await screen.findByText("Other")).toBeTruthy();
});

it("a stale event is dismissed quietly when the backend says it expired", async () => {
  answers = async () => "expired";
  await send();
  await userEvent.click(await restartButton());
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
  expect(toast.error).not.toHaveBeenCalled();
});

it("automatic requests restart without a dialog", async () => {
  await send({ automatic: true, seq: 6 });
  await waitFor(() =>
    expect(invoke).toHaveBeenCalledWith("desktop_restart_answer", {
      id: "a",
      seq: 6,
      force: false,
    }),
  );
  expect(screen.queryByRole("dialog")).toBeNull();
});

it("asks a second time before force quitting, then forces", async () => {
  const calls: boolean[] = [];
  answers = async (_c, args) => {
    const force = (args as { force: boolean }).force;
    calls.push(force);
    return force ? "opened" : "confirm";
  };
  await send();
  await userEvent.click(await restartButton());
  const kill = await screen.findByRole("button", {
    name: /instances\.kill|Force quit and restart/,
  });
  expect(calls).toEqual([false]);
  expect(screen.getByRole("dialog")).toBeTruthy();
  await userEvent.click(kill);
  await waitFor(() => expect(calls).toEqual([false, true]));
  await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
});

it("cancelling the force dialog leaves the app running", async () => {
  answers = async () => "confirm";
  await send();
  await userEvent.click(await restartButton());
  await screen.findByRole("button", { name: /instances\.kill|Force quit/ });
  await userEvent.click(
    screen.getByRole("button", { name: /common\.cancel|Cancel/ }),
  );
  expect(invoke).toHaveBeenCalledTimes(1);
  expect(screen.queryByRole("dialog")).toBeNull();
});

it("a backend failure (process gone, restart timed out) shows one error and clears", async () => {
  answers = async () => {
    throw "close";
  };
  await send();
  await userEvent.click(await restartButton());
  await waitFor(() => expect(toast.error).toHaveBeenCalledTimes(1));
  expect(screen.queryByRole("dialog")).toBeNull();
});

it("ignores backend events and unsubscribes outside Windows", async () => {
  vi.spyOn(navigator, "userAgent", "get").mockReturnValue("Macintosh");
  vi.mocked(listen).mockClear();
  const { unmount } = render(<InstanceRestart />);
  expect(listen).not.toHaveBeenCalled();
  unmount();
});

it("stops listening when unmounted", async () => {
  const { unmount } = render(<InstanceRestart />);
  unmount();
  await waitFor(() => expect(unlisten).toHaveBeenCalled());
});
