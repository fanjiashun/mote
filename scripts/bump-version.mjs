#!/usr/bin/env node
/**
 * 统一同步 Mote 全仓库 4 处版本号（单一事实源同步工具）
 *
 * 用法：
 *   node scripts/bump-version.mjs 0.2.0
 *   node scripts/bump-version.mjs --check
 */

import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const rootDir = path.resolve(__dirname, "..");

const FILES = {
  rootCargo: path.join(rootDir, "Cargo.toml"),
  tauriCargo: path.join(rootDir, "apps/desktop/src-tauri/Cargo.toml"),
  tauriConf: path.join(rootDir, "apps/desktop/src-tauri/tauri.conf.json"),
  desktopPkg: path.join(rootDir, "apps/desktop/package.json"),
};

const SEMVER_RE = /^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/;

function readVersions() {
  const rootCargo = fs.readFileSync(FILES.rootCargo, "utf8");
  const tauriCargo = fs.readFileSync(FILES.tauriCargo, "utf8");
  const tauriConf = JSON.parse(fs.readFileSync(FILES.tauriConf, "utf8"));
  const desktopPkg = JSON.parse(fs.readFileSync(FILES.desktopPkg, "utf8"));

  const rootMatch = rootCargo.match(/\[workspace\.package\][\s\S]*?^version\s*=\s*"([^"]+)"/m);
  const tauriCargoMatch = tauriCargo.match(/\[package\][\s\S]*?^version\s*=\s*"([^"]+)"/m);

  return {
    "Cargo.toml (workspace)": rootMatch?.[1] ?? "UNKNOWN",
    "apps/desktop/src-tauri/Cargo.toml": tauriCargoMatch?.[1] ?? "UNKNOWN",
    "apps/desktop/src-tauri/tauri.conf.json": tauriConf.version ?? "UNKNOWN",
    "apps/desktop/package.json": desktopPkg.version ?? "UNKNOWN",
  };
}

function replaceSectionVersion(content, sectionHeader, nextVersion) {
  const idx = content.indexOf(sectionHeader);
  if (idx === -1) {
    throw new Error(`未找到段落 ${sectionHeader}`);
  }
  const head = content.slice(0, idx);
  const tail = content.slice(idx);
  const replaced = tail.replace(
    /^(version\s*=\s*")([^"]+)(")/m,
    `$1${nextVersion}$3`,
  );
  if (replaced === tail) {
    throw new Error(`在 ${sectionHeader} 下未找到 version 字段`);
  }
  return head + replaced;
}

const arg = process.argv[2]?.trim();

if (!arg || arg === "--check") {
  const versions = readVersions();
  const unique = new Set(Object.values(versions));
  for (const [file, ver] of Object.entries(versions)) {
    console.log(`${file.padEnd(42)} ${ver}`);
  }
  if (unique.size !== 1) {
    console.error("\n版本号不一致，请运行: node scripts/bump-version.mjs <version>");
    process.exit(1);
  }
  console.log(`\n全部 4 处版本号已同步: ${[...unique][0]}`);
  process.exit(0);
}

const nextVersion = arg.replace(/^v/, "");
if (!SEMVER_RE.test(nextVersion)) {
  console.error(`无效的语义化版本号: "${arg}"（示例: 0.1.1 或 0.2.0-beta.1）`);
  process.exit(1);
}

// 1. 根目录 Cargo.toml
{
  const raw = fs.readFileSync(FILES.rootCargo, "utf8");
  const updated = replaceSectionVersion(raw, "[workspace.package]", nextVersion);
  fs.writeFileSync(FILES.rootCargo, updated, "utf8");
}

// 2. apps/desktop/src-tauri/Cargo.toml
{
  const raw = fs.readFileSync(FILES.tauriCargo, "utf8");
  const updated = replaceSectionVersion(raw, "[package]", nextVersion);
  fs.writeFileSync(FILES.tauriCargo, updated, "utf8");
}

// 3. apps/desktop/src-tauri/tauri.conf.json
{
  const raw = fs.readFileSync(FILES.tauriConf, "utf8");
  const updated = raw.replace(
    /("version"\s*:\s*")([^"]+)(")/,
    `$1${nextVersion}$3`,
  );
  fs.writeFileSync(FILES.tauriConf, updated, "utf8");
}

// 4. apps/desktop/package.json
{
  const raw = fs.readFileSync(FILES.desktopPkg, "utf8");
  const updated = raw.replace(
    /("version"\s*:\s*")([^"]+)(")/,
    `$1${nextVersion}$3`,
  );
  fs.writeFileSync(FILES.desktopPkg, updated, "utf8");
}

console.log(`已同步 4 处版本号至 ${nextVersion}:`);
for (const [file, ver] of Object.entries(readVersions())) {
  console.log(`  ✓ ${file.padEnd(40)} ${ver}`);
}
