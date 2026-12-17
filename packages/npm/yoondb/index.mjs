import { execFileSync } from "node:child_process";
import { resolveBinaryPath } from "./bin/yoondb.js";

const EXEC_OPTS = {
  encoding: "utf8",
  maxBuffer: 16 * 1024 * 1024,
};

function runSubcommandJson(subcommand, dbPath, payload) {
  const binPath = resolveBinaryPath();
  const stdout = execFileSync(
    binPath,
    [subcommand, "--db", dbPath, "--json", "-"],
    { ...EXEC_OPTS, input: JSON.stringify(payload) }
  );
  return JSON.parse(stdout);
}

export function commit(dbPath, payload) {
  return runSubcommandJson("commit", dbPath, payload);
}

export function query(dbPath, payload) {
  return runSubcommandJson("query", dbPath, payload);
}

export function compile(dbPath, payload) {
  return runSubcommandJson("compile", dbPath, payload);
}

export function capsule(dbPath, opts = {}) {
  const binPath = resolveBinaryPath();
  const args = ["capsule", "--db", dbPath];
  if (opts.branch) args.push("--branch", opts.branch);
  if (opts.from !== undefined) args.push("--from", String(opts.from));
  if (opts.to !== undefined) args.push("--to", String(opts.to));
  return execFileSync(binPath, args, EXEC_OPTS);
}
