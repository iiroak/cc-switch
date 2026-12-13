import { describe, expect, it } from "vitest";
import {
  appDisplayName,
  appShortName,
  isProfileApp,
} from "@/components/usage/RequestLogTable";

describe("usage app label for Claude Desktop profiles", () => {
  const names = new Map([["f5c12037-ce60", "Claude Official"]]);

  it("shows the profile name instead of the raw source id", () => {
    expect(appDisplayName("desktop-profile-f5c12037-ce60", names)).toBe(
      "Claude Official",
    );
    expect(appShortName("desktop-profile-f5c12037-ce60", names)).toBe(
      "Claude Official",
    );
  });

  it("falls back to a short readable label when the profile was removed", () => {
    expect(appDisplayName("desktop-profile-f5c12037-ce60-46a6")).toBe(
      "Desktop f5c12037",
    );
    expect(appShortName("desktop-profile-zz", new Map())).toBe("Desktop zz");
  });

  it("leaves normal apps alone", () => {
    expect(appShortName("claude-desktop", names)).toBe("Desktop");
    expect(appDisplayName("codex", names)).toBe("Codex");
    expect(isProfileApp("claude-desktop")).toBe(false);
    expect(isProfileApp("desktop-profile-x")).toBe(true);
  });
});
