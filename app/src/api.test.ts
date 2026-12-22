import { expect, it, vi } from "vitest";
import shellSource from "../src-tauri/src/lib.rs?raw";
import { api } from "./api";

const invoke = vi.hoisted(() => vi.fn());
vi.mock("@tauri-apps/api/core", () => ({ invoke }));

// A checkout on Windows has CRLF.
const shell = shellSource.replaceAll("\r\n", "\n");
const sorted = (names: Iterable<string>) => [...names].sort();

/** Each `#[tauri::command]` of the shell, with the arguments it takes from the frontend. */
function shellCommands(): Record<string, string[]> {
  const found = shell.matchAll(
    /^#\[tauri::command\]\n(?:#\[.*\n)*(?:pub )?(?:async )?fn (\w+)\(([^)]*)\)/gm,
  );
  return Object.fromEntries(
    [...found].map(([, name, params]) => {
      const args = [...params.matchAll(/(\w+): ([\w:]+)/g)].filter(([, , type]) => type !== "State");
      return [name, sorted(args.map(([, arg]) => arg))];
    }),
  );
}

// Tauri drops an argument that the command does not know, and passes `None` for an optional
// one that is missing. So neither side notices a misspelled name (#362).
it("calls the shell's commands by their names, with the arguments they take", () => {
  const called = Object.values(api).map((call) => {
    invoke.mockClear();
    (call as (...args: unknown[]) => unknown)();
    const [name, args] = invoke.mock.calls[0];
    const snake = Object.keys(args).map((a) => a.replace(/[A-Z]/g, (c) => `_${c.toLowerCase()}`));
    return [name, sorted(snake)];
  });
  expect(Object.fromEntries(called)).toEqual(shellCommands());
});

it("reads every command that the shell registers", () => {
  const [, registered] = shell.match(/generate_handler!\[([^\]]*)\]/)!;
  const commands = shellCommands();
  expect(sorted(Object.keys(commands))).toEqual(sorted(registered.match(/\w+/g)!));
  expect(commands.trace_graph).toEqual(["limits", "projection", "session_id", "steps"]);
});
