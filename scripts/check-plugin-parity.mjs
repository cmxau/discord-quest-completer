// Fails when a @tauri-apps/plugin-* JS package invokes a command its Rust plugin does not have, or
// when its major.minor differs from the Rust crate's (`tauri build` refuses that mismatch too).
// Tauri reports such a call as "not allowed by ACL" at runtime (that is how 26.11.1 broke the Steam
// dialog), so catch it at build time. Needs src-tauri/gen/schemas/acl-manifests.json, which the
// Rust build writes (`cargo test` or `tauri build` first).
import { readFileSync, readdirSync, existsSync } from 'node:fs';

const manifestPath = 'src-tauri/gen/schemas/acl-manifests.json';
if (!existsSync(manifestPath)) {
  console.error(`${manifestPath} is missing: build the Rust crate first.`);
  process.exit(1);
}
const manifests = JSON.parse(readFileSync(manifestPath, 'utf8'));

let failed = false;
const lock = readFileSync('src-tauri/Cargo.lock', 'utf8');
const rustVersion = crate => lock.match(new RegExp(`name = "${crate}"\\r?\\nversion = "([^"]+)"`))?.[1];
const minor = v => v?.split('.').slice(0, 2).join('.');
for (const dir of readdirSync('node_modules/@tauri-apps').filter(d => d.startsWith('plugin-'))) {
  const plugin = dir.slice('plugin-'.length);
  const rust = manifests[plugin];
  if (!rust) continue; // not used by the Rust side, nothing to compare
  const jsVersion = JSON.parse(readFileSync(`node_modules/@tauri-apps/${dir}/package.json`, 'utf8')).version;
  const crateVersion = rustVersion(`tauri-plugin-${plugin}`);
  if (minor(jsVersion) !== minor(crateVersion)) {
    console.error(`@tauri-apps/${dir} ${jsVersion} and tauri-plugin-${plugin} ${crateVersion} must be on the same major.minor version.`);
    failed = true;
  }
  const known = new Set(Object.values(rust.permissions).flatMap(p => p.commands?.allow ?? []));
  const jsDir = `node_modules/@tauri-apps/${dir}/dist-js`;
  const used = new Set();
  for (const file of readdirSync(jsDir).filter(f => f.endsWith('.js'))) {
    for (const [, cmd] of readFileSync(`${jsDir}/${file}`, 'utf8').matchAll(new RegExp(`plugin:${plugin}\\|([a-z_]+)`, 'g'))) {
      used.add(cmd);
    }
  }
  for (const cmd of used) {
    if (!known.has(cmd)) {
      console.error(`@tauri-apps/${dir} calls plugin:${plugin}|${cmd}, which the Rust plugin does not provide. Update the two to matching versions.`);
      failed = true;
    }
  }
  console.log(`${plugin}: JS uses [${[...used].join(', ')}], Rust provides [${[...known].join(', ')}]`);
}
process.exit(failed ? 1 : 0);
