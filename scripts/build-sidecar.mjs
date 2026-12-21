// Compila o `spark-mcp` em release e o copia para `src-tauri/binaries/spark-mcp-<target-triple>[.exe]`,
// o nome que o Tauri espera para `bundle.externalBin`. Roda local e na CI.
//
// Uso: `npm run build:sidecar` (também é chamado pelo `beforeBuildCommand` do Tauri).
// Respeita CARGO_TARGET_DIR e `--target <triple>` (ou TAURI_ENV_TARGET_TRIPLE, definido pelo Tauri CLI).
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, existsSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const argTarget = process.argv.includes("--target")
  ? process.argv[process.argv.indexOf("--target") + 1]
  : undefined;

function hostTriple() {
  const out = execFileSync("rustc", ["-vV"], { encoding: "utf8" });
  const m = out.match(/^host:\s*(\S+)/m);
  if (!m) throw new Error("não consegui descobrir o target triple (rustc -vV)");
  return m[1];
}

const triple = argTarget ?? process.env.TAURI_ENV_TARGET_TRIPLE ?? hostTriple();
const isWindows = triple.includes("windows");
const ext = isWindows ? ".exe" : "";

const cargoArgs = ["build", "-p", "spark-mcp", "--release", "--locked"];
if (argTarget || process.env.TAURI_ENV_TARGET_TRIPLE) cargoArgs.push("--target", triple);
console.log(`> cargo ${cargoArgs.join(" ")}`);
execFileSync("cargo", cargoArgs, { cwd: root, stdio: "inherit" });

const targetDir = resolve(root, process.env.CARGO_TARGET_DIR ?? "target");
const built = join(
  targetDir,
  ...(argTarget || process.env.TAURI_ENV_TARGET_TRIPLE ? [triple] : []),
  "release",
  `spark-mcp${ext}`,
);
if (!existsSync(built)) throw new Error(`binário não encontrado: ${built}`);

const destDir = join(root, "src-tauri", "binaries");
mkdirSync(destDir, { recursive: true });
const dest = join(destDir, `spark-mcp-${triple}${ext}`);
copyFileSync(built, dest);
console.log(`sidecar: ${dest}`);
