/**
 * Plugin entry point: option parsing and the declared plugin identity
 * (spec 05 §3 options: `machine`, `dir`, `threshold`, `teamKeys`,
 * `featureSkills`, `credentials`, `flushSeconds`).
 */

import { describe, expect, test } from "bun:test";
import { homedir } from "node:os";
import { join } from "node:path";
import plugin, { readOptions } from "../src/index.ts";

describe("readOptions", () => {
  test("falls back to the hostname and the XDG data directory", () => {
    const options = readOptions(undefined);
    expect(options.machine.length).toBeGreaterThan(0);
    expect(options.dir.endsWith(join("autosched", "work-reports", options.machine))).toBe(true);
    expect(options.credentials.endsWith(join("autosched", "work-report-upload.json"))).toBe(true);
    expect(options.flushSeconds).toBe(60);
    expect(options.detector).toEqual({});
  });

  test("reads every documented option", () => {
    const options = readOptions({
      machine: "zbook",
      dir: "/tmp/wr",
      threshold: 0.85,
      teamKeys: ["FAH", "LOG"],
      featureSkills: ["model-w-feature", "acme-feature"],
      credentials: "/tmp/upload.json",
      flushSeconds: 5,
    });
    expect(options.machine).toBe("zbook");
    expect(options.dir).toBe("/tmp/wr");
    expect(options.credentials).toBe("/tmp/upload.json");
    expect(options.flushSeconds).toBe(5);
    expect(options.detector.threshold).toBe(0.85);
    expect(options.detector.teamKeys).toEqual(["FAH", "LOG"]);
    expect(options.detector.featureSkills).toEqual(["model-w-feature", "acme-feature"]);
  });

  test("expands a home-relative dir and credentials path", () => {
    const options = readOptions({
      dir: "~/work-reports/zbook",
      credentials: "~/.config/autosched/work-report-upload.json",
    });
    expect(options.dir).toBe(join(homedir(), "work-reports/zbook"));
    expect(options.credentials).toBe(join(homedir(), ".config/autosched/work-report-upload.json"));
  });

  test("derives the directory from the configured machine name", () => {    const options = readOptions({ machine: "other-box" });
    expect(options.dir).toContain(join("work-reports", "other-box"));
    expect(options.outboxDir).toContain(join("work-report-outbox", "other-box"));
  });

  test("ignores malformed option values", () => {
    const options = readOptions({
      machine: 42,
      threshold: "nope",
      teamKeys: [1, "LOG", null],
      featureSkills: "",
      credentials: 42,
      flushSeconds: -1,
    });
    expect(options.machine.length).toBeGreaterThan(0);
    expect(options.credentials.endsWith(join("autosched", "work-report-upload.json"))).toBe(true);
    expect(options.flushSeconds).toBe(60);
    expect(options.detector.threshold).toBeUndefined();
    expect(options.detector.teamKeys).toEqual(["LOG"]);
    expect(options.detector.featureSkills).toBeUndefined();
  });
});

describe("plugin definition", () => {
  test("has the id and setup hook OpenCode expects", () => {
    expect(plugin.id).toBe("autosched.work-report");
    expect(typeof plugin.setup).toBe("function");
  });
});
