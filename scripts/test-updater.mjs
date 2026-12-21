// Teste do fluxo do atualizador contra um servidor local, com chaves de TESTE temporárias
// (nunca a chave do projeto). Uso: npm run test:updater
//
// Gera dois pares de chaves minisign, assina um "instalador" falso de versão 99.0.0, escreve os
// latest.json (versão maior, versão igual e adulterado) e roda src-tauri/tests/updater_e2e.rs, que
// sobe um servidor HTTP local e exercita o plugin: detectar, baixar e validar (para antes de instalar).
import { spawnSync } from "node:child_process";
import { mkdtempSync, writeFileSync, readFileSync, rmSync } from "node:fs";
import { randomBytes } from "node:crypto";
import { tmpdir } from "node:os";
import { join } from "node:path";

const dir = mkdtempSync(join(tmpdir(), "spark-updater-e2e-"));
const run = (args) => {
  const r = spawnSync("npx", ["tauri", ...args], { stdio: "inherit", shell: true });
  if (r.status !== 0) throw new Error(`tauri ${args.join(" ")} falhou`);
};

try {
  const key = join(dir, "test.key");
  const other = join(dir, "other.key");
  run(["signer", "generate", "--ci", "-p", "teste", "-w", key]);
  run(["signer", "generate", "--ci", "-p", "teste", "-w", other]);

  const name = "Spark_99.0.0_x64-setup.exe";
  const installer = join(dir, name);
  writeFileSync(installer, Buffer.concat([Buffer.from("MZ"), randomBytes(200_000)]));
  run(["signer", "sign", "-f", key, "-p", "teste", installer]);
  const sig = readFileSync(`${installer}.sig`, "utf8").trim();

  // A porta só existe quando o teste sobe o servidor: ele troca {{PORT}} ao servir os manifestos.
  const manifest = (version, signature) =>
    JSON.stringify({
      version,
      notes: "Teste",
      pub_date: "2026-01-01T00:00:00Z",
      platforms: {
        "windows-x86_64": { signature, url: `http://127.0.0.1:{{PORT}}/${name}` },
      },
    });
  writeFileSync(join(dir, "latest.json"), manifest("99.0.0", sig));
  writeFileSync(join(dir, "latest-same.json"), manifest("0.1.1", sig));
  // Adulterado: assinatura válida, mas de OUTRO conteúdo.
  const otherSig = (() => {
    const f = join(dir, "other.bin");
    writeFileSync(f, randomBytes(64));
    run(["signer", "sign", "-f", key, "-p", "teste", f]);
    return readFileSync(`${f}.sig`, "utf8").trim();
  })();
  writeFileSync(join(dir, "latest-tampered.json"), manifest("99.0.0", otherSig));

  const r = spawnSync(
    "cargo",
    ["test", "-p", "spark", "--test", "updater_e2e", "--", "--ignored", "--nocapture"],
    { stdio: "inherit", shell: true, env: { ...process.env, SPARK_E2E_DIR: dir } },
  );
  process.exitCode = r.status ?? 1;
} finally {
  rmSync(dir, { recursive: true, force: true });
}
