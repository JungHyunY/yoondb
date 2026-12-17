#!/usr/bin/env node
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import path from "node:path";

const PLATFORMS = [
  {
    dir: "yoondb-win32-x64",
    pkgName: "@yoondb/cli-win32-x64",
    artifactDir: "raw-bin-windows-x86_64",
    binName: "yoondb.exe",
    os: "win32",
    arch: "x64",
    chmod: false,
  },
  {
    dir: "yoondb-darwin-arm64",
    pkgName: "@yoondb/cli-darwin-arm64",
    artifactDir: "raw-bin-macos-aarch64",
    binName: "yoondb",
    os: "darwin",
    arch: "arm64",
    chmod: true,
  },
  {
    dir: "yoondb-darwin-x64",
    pkgName: "@yoondb/cli-darwin-x64",
    artifactDir: "raw-bin-macos-x86_64",
    binName: "yoondb",
    os: "darwin",
    arch: "x64",
    chmod: true,
  },
  {
    dir: "yoondb-linux-x64-gnu",
    pkgName: "@yoondb/cli-linux-x64-gnu",
    artifactDir: "raw-bin-linux-x86_64-gnu",
    binName: "yoondb",
    os: "linux",
    arch: "x64",
    chmod: true,
  },
];

function parseArgs(argv) {
  const opts = {
    version: "0.2.0",
    artifactsDir: "",
    outDir: "dist/npm",
    currentPlatformOnly: false,
    skipMacos: false,
  };
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--version" && argv[i + 1]) opts.version = argv[++i];
    else if (a === "--artifacts-dir" && argv[i + 1]) opts.artifactsDir = argv[++i];
    else if (a === "--out-dir" && argv[i + 1]) opts.outDir = argv[++i];
    else if (a === "--current-platform-only") opts.currentPlatformOnly = true;
    else if (a === "--skip-macos") opts.skipMacos = true;
  }
  return opts;
}

function updatePackageJson(pkgJsonPath, version, updateOptionalDeps = false) {
  const pkg = JSON.parse(fs.readFileSync(pkgJsonPath, "utf8"));
  pkg.version = version;
  if (updateOptionalDeps && pkg.optionalDependencies) {
    for (const k of Object.keys(pkg.optionalDependencies)) {
      pkg.optionalDependencies[k] = version;
    }
  }
  fs.writeFileSync(pkgJsonPath, JSON.stringify(pkg, null, 2) + "\n", "utf8");
}

function npmPack(pkgDir, outDirAbs) {
  const npmCmd = process.platform === "win32" ? "npm.cmd" : "npm";
  const stdout = execFileSync(
    npmCmd,
    ["pack", "--pack-destination", outDirAbs],
    { cwd: pkgDir, encoding: "utf8", shell: process.platform === "win32" }
  );
  return stdout.trim().split(/\r?\n/).pop();
}

function main() {
  const opts = parseArgs(process.argv.slice(2));
  const rootDir = process.cwd();
  const npmRoot = path.join(rootDir, "packages", "npm");
  const outDirAbs = path.resolve(rootDir, opts.outDir);
  fs.mkdirSync(outDirAbs, { recursive: true });

  let targets = opts.currentPlatformOnly
    ? PLATFORMS.filter((p) => p.os === process.platform && p.arch === process.arch)
    : PLATFORMS;
  if (opts.skipMacos) {
    targets = targets.filter((p) => p.os !== "darwin");
  }

  if (targets.length === 0) {
    throw new Error(`No matching npm platform target for ${process.platform}:${process.arch}`);
  }

  const packed = [];

  for (const plat of targets) {
    const pkgDir = path.join(npmRoot, plat.dir);
    updatePackageJson(path.join(pkgDir, "package.json"), opts.version, false);

    const srcBin = opts.artifactsDir
      ? path.join(path.resolve(rootDir, opts.artifactsDir), plat.artifactDir, plat.binName)
      : path.join(rootDir, "target", "release", plat.binName);

    if (!fs.existsSync(srcBin)) {
      throw new Error(`Missing binary for ${plat.pkgName}: ${srcBin}`);
    }

    const destBinDir = path.join(pkgDir, "bin");
    fs.mkdirSync(destBinDir, { recursive: true });
    const destBin = path.join(destBinDir, plat.binName);
    fs.copyFileSync(srcBin, destBin);
    if (plat.chmod && process.platform !== "win32") {
      fs.chmodSync(destBin, 0o755);
    }

    packed.push(npmPack(pkgDir, outDirAbs));
  }

  const metaDir = path.join(npmRoot, "yoondb");
  updatePackageJson(path.join(metaDir, "package.json"), opts.version, true);
  packed.push(npmPack(metaDir, outDirAbs));

  console.log(JSON.stringify({ version: opts.version, outDir: outDirAbs, tarballs: packed }, null, 2));
}

main();
