import { readFileSync } from 'node:fs';

const tauriPath = 'src-tauri/tauri.conf.json';
const cargoTomlPath = 'src-tauri/Cargo.toml';
const packagePath = 'package.json';
const cargoLockPath = 'Cargo.lock';
const packageLockPath = 'package-lock.json';

const tauriVersion = JSON.parse(readFileSync(tauriPath, 'utf8')).version;
const cargoToml = readFileSync(cargoTomlPath, 'utf8');
const cargoTomlMatch = cargoToml.match(/^\[package\][\s\S]*?^version\s*=\s*"([^"]+)"/m);
const packageVersion = JSON.parse(readFileSync(packagePath, 'utf8')).version;
const cargoLock = readFileSync(cargoLockPath, 'utf8');
const cargoLockMatch = cargoLock.match(/^\[\[package]]\r?\nname = "bunt"\r?\nversion = "([^"]+)"/m);
const packageLock = JSON.parse(readFileSync(packageLockPath, 'utf8'));

if (!cargoTomlMatch) {
  throw new Error(`Не нашёл версию пакета в ${cargoTomlPath}`);
}
if (!cargoLockMatch) {
  throw new Error(`Не нашёл пакет bunt в ${cargoLockPath}`);
}
if (!packageLock.packages?.['']) {
  throw new Error(`Не нашёл корневой пакет в ${packageLockPath}`);
}

const versions = {
  [tauriPath]: tauriVersion,
  [cargoTomlPath]: cargoTomlMatch[1],
  [packagePath]: packageVersion,
  [`${cargoLockPath} (bunt)`]: cargoLockMatch[1],
  [packageLockPath]: packageLock.version,
  [`${packageLockPath} packages[""]`]: packageLock.packages[''].version,
};
const expected = process.argv[2]?.replace(/^v/, '');
const mismatch = Object.entries(versions).filter(([, value]) => value !== tauriVersion);
if (expected && tauriVersion !== expected) {
  mismatch.push(['git tag', expected]);
}

if (mismatch.length) {
  console.error('Версии не совпадают:');
  for (const [source, value] of Object.entries(versions)) {
    console.error(`  ${source}: ${value}`);
  }
  if (expected && tauriVersion !== expected) {
    console.error(`  ожидаемая версия из тега: ${expected}`);
  }
  process.exit(1);
}

console.log(`Все версии совпадают: ${tauriVersion}${expected ? ` (тег v${expected})` : ''}`);
