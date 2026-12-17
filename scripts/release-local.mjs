#!/usr/bin/env node
/**
 * Mote 本机一键编译、Minisign 签名并上传 GitHub Release 脚本（macOS）
 *
 * 用法：
 *   node scripts/release-local.mjs                 # 编译签名并创建/更新 Draft Release
 *   node scripts/release-local.mjs --publish       # 编译签名并直接正式发布
 *   node scripts/release-local.mjs --skip-build    # 跳过重新编译，仅重新生成 latest.json 并上传
 *   node scripts/release-local.mjs --notes "更新说明"
 */

import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { spawnSync } from "node:child_process";
import { fileURLToPath } from "node:url";

const __dirname = path.dirname(fileURLToPath(import.meta.url));
const rootDir = path.resolve(__dirname, "..");
const desktopDir = path.join(rootDir, "apps/desktop");
const tauriDir = path.join(desktopDir, "src-tauri");
const REPO = "fanjiashun/mote";

const args = process.argv.slice(2);
const shouldPublish = args.includes("--publish");
const skipBuild = args.includes("--skip-build");
const notesIdx = args.indexOf("--notes");
const customNotes =
  notesIdx >= 0 && args[notesIdx + 1] ? args[notesIdx + 1].trim() : null;

function run(cmd, cmdArgs, opts = {}) {
  const res = spawnSync(cmd, cmdArgs, {
    stdio: "inherit",
    ...opts,
  });
  if (res.error) {
    throw res.error;
  }
  if (res.status !== 0) {
    throw new Error(`命令执行失败 (${res.status}): ${cmd} ${cmdArgs.join(" ")}`);
  }
}

function runQuiet(cmd, cmdArgs, opts = {}) {
  return spawnSync(cmd, cmdArgs, {
    encoding: "utf8",
    ...opts,
  });
}

function findSingleFile(dir, matcher) {
  if (!fs.existsSync(dir)) return null;
  const files = fs
    .readdirSync(dir)
    .filter((name) => matcher(name))
    .map((name) => {
      const full = path.join(dir, name);
      return { full, name, mtimeMs: fs.statSync(full).mtimeMs };
    })
    .sort((a, b) => b.mtimeMs - a.mtimeMs);
  return files[0] ?? null;
}

// 1. 校验 4 处版本号一致
run("node", [path.join(rootDir, "scripts/bump-version.mjs"), "--check"], {
  cwd: rootDir,
});

const tauriConf = JSON.parse(
  fs.readFileSync(path.join(tauriDir, "tauri.conf.json"), "utf8"),
);
const version = tauriConf.version;
const tag = `v${version}`;
const arch = process.arch === "arm64" ? "aarch64" : "x86_64";
const platformKey = `darwin-${arch}`;

// 2. 加载本地 Minisign 私钥
const keyPath =
  process.env.TAURI_SIGNING_PRIVATE_KEY_PATH ||
  path.join(os.homedir(), ".tauri/mote.key");
if (!fs.existsSync(keyPath)) {
  throw new Error(`未找到签名私钥文件: ${keyPath}`);
}
const privateKey = fs.readFileSync(keyPath, "utf8").trim();
if (!privateKey) {
  throw new Error(`签名私钥文件为空: ${keyPath}`);
}

const buildEnv = {
  ...process.env,
  CI: "true",
  TAURI_SIGNING_PRIVATE_KEY: privateKey,
  TAURI_SIGNING_PRIVATE_KEY_PASSWORD:
    process.env.TAURI_SIGNING_PRIVATE_KEY_PASSWORD ?? "",
};

// 3. 编译并生成签名更新包（.dmg + .app.tar.gz + .app.tar.gz.sig）
if (!skipBuild) {
  console.log(`\n==> 开始编译并签名 Mote ${tag} (${platformKey})...\n`);
  run("pnpm", ["dlx", "@tauri-apps/cli", "build"], {
    cwd: desktopDir,
    env: buildEnv,
  });
}

// 4. 收集产物并整理到临时发布目录（规范无空格文件名，保证 latest.json URL 与附件名 100% 一致）
const bundleRoot = path.join(tauriDir, "target/release/bundle");
const macosDir = path.join(bundleRoot, "macos");
const dmgDir = path.join(bundleRoot, "dmg");

const tarGz = findSingleFile(macosDir, (n) => n.endsWith(".app.tar.gz"));
const tarSig = findSingleFile(macosDir, (n) => n.endsWith(".app.tar.gz.sig"));
const dmgFile = findSingleFile(dmgDir, (n) => n.endsWith(".dmg"));

if (!tarGz || !tarSig) {
  throw new Error(
    `未在 ${macosDir} 找到 .app.tar.gz 或 .sig 更新产物，请确认 tauri.conf.json 中已开启 createUpdaterArtifacts 且签名成功`,
  );
}

const stagingDir = fs.mkdtempSync(path.join(os.tmpdir(), `mote-release-${tag}-`));
const normalizedTarName = `Mote_${version}_${arch}.app.tar.gz`;
const normalizedSigName = `${normalizedTarName}.sig`;
const normalizedDmgName = `Mote_${version}_${arch}.dmg`;

const stagedTar = path.join(stagingDir, normalizedTarName);
const stagedSig = path.join(stagingDir, normalizedSigName);
fs.copyFileSync(tarGz.full, stagedTar);
fs.copyFileSync(tarSig.full, stagedSig);

const uploadFiles = [stagedTar, stagedSig];
if (dmgFile) {
  const stagedDmg = path.join(stagingDir, normalizedDmgName);
  fs.copyFileSync(dmgFile.full, stagedDmg);
  uploadFiles.push(stagedDmg);
}

const signature = fs.readFileSync(stagedSig, "utf8").trim();
const pubDate = new Date().toISOString();
const notesBody =
  customNotes ||
  [
    `Mote ${tag} 正式发布。`,
    "",
    "首次安装提示（未公证构建）：若 macOS 提示“无法验证开发者”，请前往「系统设置 → 隐私与安全性」点击「仍要打开」，或在终端运行 `xattr -cr /Applications/Mote.app`。放行一次后，后续版本可直接在 Mote「设置 → 关于与更新」内一键原地升级。",
  ].join("\n");

const latestJson = {
  version,
  notes: notesBody,
  pub_date: pubDate,
  platforms: {
    [platformKey]: {
      signature,
      url: `https://github.com/${REPO}/releases/download/${tag}/${normalizedTarName}`,
    },
  },
};

const stagedLatest = path.join(stagingDir, "latest.json");
fs.writeFileSync(stagedLatest, `${JSON.stringify(latestJson, null, 2)}\n`, "utf8");
uploadFiles.push(stagedLatest);

console.log("\n==> 已准备发布附件：");
for (const f of uploadFiles) {
  const mb = (fs.statSync(f).size / (1024 * 1024)).toFixed(2);
  console.log(`  - ${path.basename(f)} (${mb} MB)`);
}

// 5. 创建或更新 GitHub Release 并上传全部附件
const viewRes = runQuiet("gh", ["release", "view", tag, "--repo", REPO]);
if (viewRes.status === 0) {
  console.log(`\n==> Release ${tag} 已存在，覆盖上传最新附件...`);
  run("gh", ["release", "upload", tag, "--repo", REPO, "--clobber", ...uploadFiles], {
    cwd: rootDir,
  });
  if (shouldPublish) {
    run("gh", ["release", "edit", tag, "--repo", REPO, "--draft=false"], {
      cwd: rootDir,
    });
  }
} else {
  console.log(
    `\n==> 创建 GitHub Release ${tag}（${shouldPublish ? "正式发布" : "草稿"}）并上传附件...`,
  );
  const createArgs = [
    "release",
    "create",
    tag,
    "--repo",
    REPO,
    "--title",
    `Mote ${tag}`,
    "--notes",
    notesBody,
  ];
  if (!shouldPublish) {
    createArgs.push("--draft");
  }
  createArgs.push(...uploadFiles);
  run("gh", createArgs, { cwd: rootDir });
}

fs.rmSync(stagingDir, { recursive: true, force: true });
console.log(`\n✓ 完成！查看发布页：https://github.com/${REPO}/releases/tag/${tag}`);
