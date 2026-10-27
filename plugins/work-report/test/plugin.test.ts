/**
 * Plugin entry point: option parsing and the declared plugin identity
 * (spec 05 §3 options: `machine`, `dir`, `threshold`, `teamKeys`,
 * `featureSkills`).
 */

import { describe, expect, test } from "bun:test";
import { join } from "node:path";
import plugin, { readOptions } from "../src/index.ts";

describe("readOptions", () => {
  test("falls back to the hostname and the XDG data directory", () => {
    const options = readOptions(undefined);
    expect(options.machine.length).toBeGreaterThan(0);
    expect(options.dir.endsWith(join("autosched", "work-reports", options.machine))).toBe(true);
    expect(options.detector).toEqual({});
  });

  test("reads every documented option", () => {
    const options = readOptions({
      machine: "zbook",
      dir: "/tmp/wr",
      threshold: 0.85,
      teamKeys: ["FAH", "LOG"],
      featureSkills: "model-w-feature, acme-feature",
    });
    expect(options.machine).toBe("zbook");
    expect(options.dir).toBe("/tmp/wr");
    expect(options.detector.threshold).toBe(0.85);
    expect(options.detector.teamKeys).toEqual(["FAH", "LOG"]);
    expect(options.detector.featureSkills).toEqual(["model-w-feature", "acme-feature"]);
  });

  test("derives the directory from the configured machine name", () => {
    const options = readOptions({ machine: "other-box" });
    expect(options.dir).toContain(join("work-reports", "other-box"));
  });

  test("ignores malformed option values", () => {
    const options = readOptions({
      machine: 42,
      threshold: "nope",
      teamKeys: [1, "LOG", null],
      featureSkills: "",
    });
    expect(options.machine.length).toBeGreaterThan(0);
    expect(options.detector.threshold).toBeUndefined();
    expect(options.detector.teamKeys).toEqual(["LOG"]);
    expect(options.detector.featureSkills).toBeUndefined();
  });

  test("accepts a numeric threshold given as a string", () => {
    expect(readOptions({ threshold: "0.5" }).detector.threshold).toBe(0.5);
  });
});

describe("plugin definition", () => {
  test("has the id and setup hook OpenCode expects", () => {
    expect(plugin.id).toBe("autosched.work-report");
    expect(typeof plugin.setup).toBe("function");
  });
});
