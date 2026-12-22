// Синхронно обновляет версию во всех manifests и lock-файлах: npm run bump -- 0.1.1
import { readFileSync, writeFileSync } from 'node:fs';

const version = process.argv[2];
if (!/^\d+\.\d+\.\d+$/.test(version ?? '')) {
  console.error('Использование: npm run bump -- 0.1.1');
  process.exit(1);
}

function replaceRequired(text, pattern, replacement, path) {
  if (!pattern.test(text)) {
    throw new Error(`Не нашёл версию в ${path}`);
  }
  return text.replace(pattern, replacement);
}

const tauriPath = 'src-tauri/tauri.conf.json';
const cargoTomlPath = 'src-tauri/Cargo.toml';
const packagePath = 'package.json';
const cargoLockPath = 'Cargo.lock';
const packageLockPath = 'package-lock.json';

const tauriText = replaceRequired(
  readFileSync(tauriPath, 'utf8'),
  /(\"version\":\s*\")[^\"]+(\")/,
  `$1${version}$2`,
  tauriPath,
);
const cargoTomlText = replaceRequired(
  readFileSync(cargoTomlPath, 'utf8'),
  /^version = \"[^\"]+\"$/m,
  `version = \"${version}\"`,
  cargoTomlPath,
);
const packageText = replaceRequired(
  readFileSync(packagePath, 'utf8'),
  /(^  \"version\":\s*\")[^\"]+(\")/m,
  `$1${version}$2`,
  packagePath,
);

const cargoLockPathPattern = /(^\[\[package\]\]\r?\nname = \"bunt\"\r?\nversion = \")[^\"]+(\")/m;
const cargoLockText = replaceRequired(
  readFileSync(cargoLockPath, 'utf8'),
  cargoLockPathPattern,
  `$1${version}$2`,
  cargoLockPath,
);

const packageLock = JSON.parse(readFileSync(packageLockPath, 'utf8'));
if (!packageLock.packages?.['']) {
  throw new Error(`Не нашёл корневой пакет в ${packageLockPath}`);
}
packageLock.version = version;
packageLock.packages[''].version = version;
const packageLockText = `${JSON.stringify(packageLock, null, 2)}\n`;

writeFileSync(tauriPath, tauriText);
writeFileSync(cargoTomlPath, cargoTomlText);
writeFileSync(packagePath, packageText);
writeFileSync(cargoLockPath, cargoLockText);
writeFileSync(packageLockPath, packageLockText);

console.log(`Версия ${version} записана в manifests и lock-файлы.`);
console.log('Проверьте результат: npm run check:version');
console.log(`После проверки добавьте изменения в Git, создайте коммит и тег v${version}.`);
