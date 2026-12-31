import { copyFileSync, mkdirSync, readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';

const { productName, version } = JSON.parse(readFileSync('src-tauri/tauri.conf.json', 'utf8'));
const source = 'src-tauri/target/release/bundle/nsis';
const installers = readdirSync(source).filter(name =>
  name.startsWith(`${productName}_${version}_`) && name.endsWith('-setup.exe')
);
if (installers.length !== 1) {
  throw new Error(`Expected one NSIS installer for ${version}, found ${installers.length}`);
}
const directory = join('dist', 'desktop', version);
mkdirSync(directory, { recursive: true });
const destination = join(directory, installers[0]);
copyFileSync(join(source, installers[0]), destination);
console.log(`Installer copied to ${destination}`);
