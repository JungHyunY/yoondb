#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import { createRequire } from "node:module";

const PLATFORM_MAP = {
  "win32:x64": ["@yoondb/cli-win32-x64", "bin/yoondb.exe"],
  "darwin:arm64": ["@yoondb/cli-darwin-arm64", "bin/yoondb"],
  "darwin:x64": ["@yoondb/cli-darwin-x64", "bin/yoondb"],
  "linux:x64": ["@yoondb/cli-linux-x64-gnu", "bin/yoondb"],
};

export function resolveBinaryPath() {
  const key = `${process.platform}:${process.arch}`;
  const entry = PLATFORM_MAP[key];
  if (!entry) {
    throw new Error(
      `Unsupported platform for yoondb: ${process.platform} (${process.arch}). Supported: win32/x64, darwin/arm64, darwin/x64, linux/x64.`
    );
  }
  const [pkg, relBin] = entry;
  const require = createRequire(import.meta.url);
  return require.resolve(`${pkg}/${relBin}`);
}

if (import.meta.url === `file://${process.argv[1]}` || process.argv[1]?.endsWith("yoondb.js") || process.argv[1]?.endsWith("yoondb")) {
  let binPath;
  try {
    binPath = resolveBinaryPath();
  } catch (err) {
    console.error(err instanceof Error ? err.message : String(err));
    process.exit(1);
  }

  const res = spawnSync(binPath, process.argv.slice(2), { stdio: "inherit" });
  if (res.error) {
    console.error(res.error.message);
    process.exit(1);
  }
  process.exit(res.status ?? 1);
}
