'use strict';

// Deterministic release-contract gates, plus optional read-only real-backup
// inspection. These are *not* a substitute for installer/tray/device tests.
const test = require('node:test');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const crypto = require('node:crypto');
const {spawnSync} = require('node:child_process');
const {gunzipSync, gzipSync} = require('node:zlib');

const root = path.resolve(__dirname, '..');
const read = relative => fs.readFileSync(path.join(root, relative), 'utf8');
const tauri = JSON.parse(read('src-tauri/tauri.conf.json'));
const capability = JSON.parse(read('src-tauri/capabilities/default.json'));
const pkg = JSON.parse(read('package.json'));
const lock = JSON.parse(read('package-lock.json'));

function decodePortableBackup(bytes) {
  return JSON.parse(gunzipSync(bytes).toString('utf8'));
}

function releaseConfigProblems(config, caps, packageJson, lockJson) {
  const problems = [];
  const version = read('src-tauri/Cargo.toml').match(/^\[package\][\s\S]*?^version\s*=\s*"([^"]+)"/m)?.[1];
  if (!version || config.version !== version || packageJson.version !== version) {
    problems.push('Tauri, Cargo and package.json versions differ');
  }
  if (lockJson.version !== version || lockJson.packages?.['']?.version !== version) {
    problems.push('package-lock.json version differs');
  }
  if (config.identifier !== 'com.orbitlauncher.desktop') problems.push('App identifier changed');
  if (config.productName !== 'Orbit Launcher') problems.push('Product name must remain Orbit Launcher');
  if (config.bundle?.active !== true ||
      JSON.stringify([...(config.bundle.targets || [])].sort()) !== JSON.stringify(['msi','nsis'])) {
    problems.push('Unsigned release targets must remain limited to NSIS/MSI');
  }
  if (config.build?.frontendDist !== '../tauri-web' ||
      config.app?.withGlobalTauri !== true) problems.push('Local Tauri renderer configuration changed');
  const windows = config.app?.windows || [];
  if (windows.length !== 1 || (windows[0].label || 'main') !== 'main' ||
      windows[0].visible !== true ||
      windows.some(w => typeof w.url === 'string' && /^https?:/i.test(w.url))) {
    problems.push('Expected one locally packaged main window');
  }
  if (caps.identifier !== 'default' || JSON.stringify(caps.windows) !== '["main"]' ||
      caps.remote != null) {
    problems.push('IPC capability is not restricted to main');
  }
  const csp = config.app?.security?.csp;
  if (typeof csp !== 'string' || !csp.includes("default-src 'self'") || !csp.includes("object-src 'none'")) {
    problems.push('Missing restrictive Tauri-level CSP');
  }
  if (config.bundle?.createUpdaterArtifacts) {
    problems.push('Updater artifact bundling must not be enabled in base tauri.conf.json');
  }
  if (JSON.stringify(caps.permissions) !== '["core:default"]') {
    problems.push('Unexpected privileged Tauri capability');
  }
  const updater = config.plugins?.updater;
  if (!updater || typeof updater !== 'object') {
    problems.push('Missing updater configuration in tauri.conf.json');
  } else {
    if (typeof updater.pubkey !== 'string' || updater.pubkey.trim().length <= 40) {
      problems.push('Invalid updater public key');
    }
    if (!Array.isArray(updater.endpoints) || !updater.endpoints.length ||
        updater.endpoints.some(url => typeof url !== 'string' || !url.startsWith('https://') || !url.endsWith('/releases/latest/download/latest.json'))) {
      problems.push('Updater endpoints must use HTTPS GitHub Releases latest.json');
    }
    if (updater.dangerousInsecureTransportProtocol === true) {
      problems.push('Insecure updater transport protocol must not be enabled');
    }
    if (updater.windows?.installMode !== 'passive') {
      problems.push('Windows updater installMode must remain passive');
    }
  }
  if (config.plugins?.shell || config.bundle?.publisher) {
    problems.push('Unexpected shell/publisher configuration');
  }
  if (packageJson.devDependencies?.electron || packageJson.devDependencies?.['electron-builder'] || packageJson.build) {
    problems.push('Legacy Electron packaging dependencies remain in package.json');
  }
  return problems;
}

test('Rust desktop installer has Orbit Launcher identity, matching versions, local window and signed updater config', () => {
  assert.deepEqual(releaseConfigProblems(tauri, capability, pkg, lock), []);
});

test('release-contract validator rejects identifier drift, legacy Electron deps, and unsafe updater/remote access', () => {
  const promoted = structuredClone(tauri);
  const caps = structuredClone(capability);
  const badPkg = structuredClone(pkg);
  promoted.identifier = 'com.example.other';
  promoted.productName = 'Renamed';
  promoted.bundle.targets = ['nsis', 'msi', 'updater'];
  promoted.bundle.createUpdaterArtifacts = true;
  promoted.app.windows[0].url = 'https://untrusted.invalid/orbit';
  promoted.app.security = {csp: null};
  promoted.plugins = {
    updater: {
      pubkey: '',
      endpoints: ['http://untrusted.invalid/latest.json'],
      dangerousInsecureTransportProtocol: true,
      windows: {installMode: 'basicUi'},
    },
    shell: {},
  };
  badPkg.devDependencies = {electron: '45.0.0'};
  caps.windows = ['*'];
  caps.permissions.push('updater:default');
  const problems = releaseConfigProblems(promoted, caps, badPkg, lock);
  assert.ok(problems.some(message => /identifier/i.test(message)));
  assert.ok(problems.some(message => /product name/i.test(message)));
  assert.ok(problems.some(message => /targets/i.test(message)));
  assert.ok(problems.some(message => /artifact bundling/i.test(message)));
  assert.ok(problems.some(message => /window/i.test(message)));
  assert.ok(problems.some(message => /capability/i.test(message)));
  assert.ok(problems.some(message => /csp/i.test(message)));
  assert.ok(problems.some(message => /privileged/i.test(message)));
  assert.ok(problems.some(message => /public key/i.test(message)));
  assert.ok(problems.some(message => /endpoints/i.test(message)));
  assert.ok(problems.some(message => /insecure/i.test(message)));
  assert.ok(problems.some(message => /installMode/i.test(message)));
  assert.ok(problems.some(message => /shell\/publisher/i.test(message)));
  assert.ok(problems.some(message => /electron/i.test(message)));
});

test('source integration contract wires signed in-app updater safely behind Rust IPC', () => {
  const cargo = read('src-tauri/Cargo.toml');
  assert.match(cargo, /tauri-plugin-updater[\s\S]*rustls-tls/);
  assert.doesNotMatch(cargo, /tauri-plugin-shell/);

  const src = read('src-tauri/src/lib.rs');
  assert.match(src, /tauri_plugin_updater::Builder::new\(\)\.build\(\)/);
  assert.match(src, /updates::UpdateManager/);
  assert.match(src, /updates::maybe_start_background_check/);

  const getStatus = src.slice(src.indexOf('"getUpdateStatus" =>'), src.indexOf('"findOnlineCover" =>'));
  assert.match(getStatus, /"getUpdateStatus"\s*=>\s*Ok\(updates::current_status\(app\)\)/);
  assert.match(getStatus, /"checkForUpdates"\s*=>\s*Ok\(updates::start_check\(app\)\)/);
  assert.match(getStatus, /"installUpdate"\s*=>\s*updates::install_prepared\(app\)/);

  const updatesSrc = read('src-tauri/src/updates.rs');
  assert.match(updatesSrc, /crate::has_busy_game/);
  assert.match(updatesSrc, /crate::settle_sessions/);
  assert.match(updatesSrc, /crate::tray::set_quitting/);
  assert.match(updatesSrc, /prepared\.update\.verify\(&prepared\.bytes\)/);
  assert.match(updatesSrc, /prepared\.update\.install\(&prepared\.bytes\)/);
  assert.doesNotMatch(updatesSrc, /download_and_install/);
});

test('Tauri first-run migration must snapshot read-only prior Rust Preview or legacy Electron SQLite', () => {
  const src = read('src-tauri/src/lib.rs');
  assert.match(src, /"com\.orbitlauncher\.rustpreview"/);
  assert.match(src, /"orbit-game-launcher"/);
  assert.match(src, /"Orbit Launcher"/);
  const migrate = src.slice(src.indexOf('fn import_legacy_library('), src.indexOf('fn valid_art_name('));
  assert.match(migrate, /if old == destination/);
  assert.match(migrate, /if target_db\.exists\(\)\s*\{/);
  assert.match(migrate, /metadata\.len\(\) == 0/);
  assert.match(migrate, /return Ok\(\(\)\);/);
  assert.match(migrate, /SQLITE_OPEN_READ_ONLY/);
  assert.match(migrate, /VACUUM INTO \?1/);
  assert.match(migrate, /temp_db/);
  assert.match(migrate, /std::fs::rename\(&temp_db, &target_db\)/);
  assert.doesNotMatch(migrate, /(?:remove_file|rename)\(\s*&?old/);
  const setup = src.slice(src.indexOf('.setup(move |app|'), src.indexOf('.invoke_handler('));
  const importAt = setup.indexOf('import_legacy_library(&data_dir)');
  const openAt = setup.search(/LibraryDatabase::open\(&?data_dir\.join\("library\.sqlite"\)\)/);
  assert.ok(importAt !== -1 && openAt !== -1, 'setup must import the legacy library and open library.sqlite');
  assert.ok(importAt < openAt, 'the legacy library is imported before the database is opened');
});

test('export/restore dialog cancellation occurs before any file or database mutation', () => {
  const src = read('src-tauri/src/lib.rs');
  const exportFlow = src.slice(src.indexOf('"exportLibrary" =>'), src.indexOf('"restoreLibrary" =>'));
  const restoreFlow = src.slice(src.indexOf('"restoreLibrary" =>'), src.indexOf('_ => Err(format!', src.indexOf('"restoreLibrary" =>')));
  const cancel = 'return Ok(Value::Null)';
  assert.ok(exportFlow.indexOf('.blocking_save_file()') >= 0);
  assert.ok(exportFlow.indexOf(cancel) > exportFlow.indexOf('.blocking_save_file()'));
  for (const operation of ['write_json_backup(', 'backup::export_backup(']) {
    assert.ok(exportFlow.indexOf(cancel) < exportFlow.indexOf(operation));
  }
  assert.ok(restoreFlow.indexOf('choose_file(app, &["orbit", "json"])') >= 0);
  assert.ok(restoreFlow.indexOf(cancel) > restoreFlow.indexOf('choose_file('));
  for (const operation of ['backup::import_backup_checked_staged(', 'db.restore_json(']) {
    assert.ok(restoreFlow.indexOf(cancel) < restoreFlow.indexOf(operation));
  }
  assert.match(restoreFlow, /staged\.finish\(restore, live_artwork\.as_ref\(\)\)/,
    'portable artwork cleanup must remain tied to the eventual database restore');
  assert.match(src.slice(src.indexOf('fn write_json_backup('), src.indexOf('fn argument(', src.indexOf('fn write_json_backup(')) > 0 ? src.indexOf('fn argument(', src.indexOf('fn write_json_backup(')) : src.length), /create_new\(true\)/);
});

test('portable backup format contract in Rust covers envelope headers, artwork fields, and bounded gunzip', () => {
  const names = ['png', 'jpg', 'webp'].map(ext => crypto.randomUUID() + '.' + ext);
  const library = {
    format:'orbit.library.v1', settings:{theme:'dark'},
    games:[{id:crypto.randomUUID(), name:'Offline Fixture', cover:names[0],
      banner:names[1], icon:names[2], total_play_seconds:1234}]
  };
  const payload = gzipSync(Buffer.from(JSON.stringify({
    format:'orbit.portable.v1',
    library,
    artwork:Object.fromEntries(names.map(name => [name, 'AAAA']))
  })));
  const decoded = decodePortableBackup(payload);
  assert.equal(decoded.format, 'orbit.portable.v1');
  assert.deepEqual(decoded.library, library);
  assert.deepEqual(Object.keys(decoded.artwork).sort(), [...names].sort());
  const rust = read('src-tauri/src/backup.rs');
  assert.match(rust, /const PORTABLE_FORMAT: &str = "orbit\.portable\.v1"/);
  assert.match(rust, /const LIBRARY_FORMAT: &str = "orbit\.library\.v1"/);
  assert.match(rust, /const ARTWORK_FIELDS: \[&str; 3\] = \["cover", "banner", "icon"\]/);
  assert.match(rust, /const MAX_ARCHIVE: u64 = 128 \* 1024 \* 1024/);
  assert.match(rust, /const MAX_UNCOMPRESSED: u64 = 192 \* 1024 \* 1024/);
  assert.match(rust, /fn gunzip_limited\(/);
});

test('optional existing backup inspection is strictly read-only and fails closed on malformed archives', {
  skip:!process.env.ORBIT_TAURI_READONLY_BACKUP
}, () => {
  const file = path.resolve(process.env.ORBIT_TAURI_READONLY_BACKUP);
  const before = fs.statSync(file);
  assert.ok(before.isFile() && before.size > 0 && before.size <= 128 * 1024 * 1024);
  const data = fs.readFileSync(file);
  if (file.toLowerCase().endsWith('.orbit')) {
    const backup = decodePortableBackup(data);
    assert.ok(Array.isArray(backup.library.games));
    assert.equal(backup.library.format, 'orbit.library.v1');
  } else if (file.toLowerCase().endsWith('.json')) {
    const library = JSON.parse(data.toString('utf8'));
    assert.equal(library.format, 'orbit.library.v1');
    assert.ok(Array.isArray(library.games));
  } else {
    assert.fail('Only .orbit or .json backup inspection is supported');
  }
  const after = fs.statSync(file);
  assert.equal(after.size, before.size);
  assert.equal(after.mtimeMs, before.mtimeMs);
});

test('Windows read-only release checker examines a synthetic SQLite header without modifying it', {
  skip:process.platform !== 'win32'
}, t => {
  const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'orbit-release-probe-'));
  t.after(() => fs.rmSync(tempDir, {recursive:true,force:true}));
  const db = path.join(tempDir, 'fixture.sqlite');
  const header = Buffer.alloc(100);
  header.write('SQLite format 3\u0000', 0, 'binary');
  fs.writeFileSync(db, header);
  const before = crypto.createHash('sha256').update(fs.readFileSync(db)).digest('hex');
  const run = spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive',
    '-ExecutionPolicy', 'Bypass', '-File', path.join(__dirname, 'windows', 'tauri-release-readonly.ps1'),
    '-LegacyDbPath', db], {encoding:'utf8', windowsHide:true, timeout:15000});
  assert.equal(run.status, 0, run.stderr || run.stdout);
  const report = JSON.parse(run.stdout.trim().split(/\r?\n/).at(-1));
  assert.equal(report.schema, 'orbit.release-readonly.v1');
  assert.equal(report.database.validHeader, true);
  assert.equal(report.database.readOnly, true);
  assert.equal(crypto.createHash('sha256').update(fs.readFileSync(db)).digest('hex'), before);
});

test('Windows release inspector flags an unsigned synthetic artifact without running it or changing backup bytes', {
  skip:process.platform !== 'win32'
}, t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'orbit-signature-probe-'));
  t.after(() => fs.rmSync(dir, {recursive:true, force:true}));
  const binary = path.join(dir, 'unsigned-fixture.exe');
  const backup = path.join(dir, 'fixture.orbit');
  fs.writeFileSync(binary, Buffer.from('not a signed Windows executable'));
  fs.writeFileSync(backup, gzipSync(Buffer.from(JSON.stringify({
    format:'orbit.portable.v1',
    library:{format:'orbit.library.v1', settings:{}, games:[]},
    artwork:{}
  }))));
  const digest = file => crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex');
  const expectedBinary = digest(binary);
  const expectedBackup = digest(backup);
  const run = spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive',
    '-ExecutionPolicy', 'Bypass', '-File', path.join(__dirname, 'windows', 'tauri-release-readonly.ps1'),
    '-ArtifactPath', binary, '-BackupPath', backup], {encoding:'utf8', windowsHide:true, timeout:15000});
  assert.equal(run.status, 0, run.stderr || run.stdout);
  const report = JSON.parse(run.stdout.trim().split(/\r?\n/).at(-1));
  assert.equal(report.schema, 'orbit.release-readonly.v1');
  assert.equal(report.artifact.signed, false);
  assert.equal(report.artifact.publisherVerified, false);
  assert.equal(typeof report.artifact.signatureChecked, 'boolean');
  if(!report.artifact.signatureChecked)assert.equal(report.artifact.signatureStatus, 'Unavailable');
  assert.equal(report.artifact.sha256, expectedBinary);
  assert.equal(report.backup.expectedHeader, true);
  assert.equal(report.mutatingActions, 0);
  assert.equal(digest(binary), expectedBinary);
  assert.equal(digest(backup), expectedBackup);
});

test('Windows release inspector reports invalid SQLite and invalid backup header instead of claiming success', {
  skip:process.platform !== 'win32'
}, t => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'orbit-bad-artifacts-'));
  t.after(() => fs.rmSync(dir, {recursive:true, force:true}));
  const db = path.join(dir, 'invalid.sqlite');
  const backup = path.join(dir, 'invalid.orbit');
  fs.writeFileSync(db, Buffer.from('not a SQLite database'));
  fs.writeFileSync(backup, Buffer.from('not a gzip archive'));
  const run = spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive',
    '-ExecutionPolicy', 'Bypass', '-File', path.join(__dirname, 'windows', 'tauri-release-readonly.ps1'),
    '-LegacyDbPath', db, '-BackupPath', backup], {encoding:'utf8', windowsHide:true, timeout:15000});
  assert.equal(run.status, 0, run.stderr || run.stdout);
  const report = JSON.parse(run.stdout.trim().split(/\r?\n/).at(-1));
  assert.equal(report.database.validHeader, false);
  assert.equal(report.backup.expectedHeader, false);
  assert.equal(report.mutatingActions, 0);
});

test('local release build runs the CI release gates before compiling and finalizes the upload set', () => {
  const script = read('scripts/windows/build-tauri-local-unsigned.ps1');
  const at = needle => {
    const index = script.indexOf(needle);
    assert.notEqual(index, -1, `build script is missing: ${needle}`);
    return index;
  };
  assert.match(script, /param\(\[switch\]\$SkipRustTests, \[switch\]\$AllowUntaggedBuild\)/);
  const tagCheck = at('refs/tags/$releaseTag^{commit}');
  const gates = ['npm.cmd run check', 'npm.cmd test', 'npm.cmd run tauri:stage', 'fmt --manifest-path', 'cargo.exe test --locked --lib']
    .map(at);
  const firstCompile = at('tauri build --target $target --no-bundle');
  assert.ok(gates.every((index, i) => index > tagCheck && (i === 0 || index > gates[i - 1])),
    'tag check, then check, test, stage, fmt and Rust tests must run in that order');
  assert.ok(gates.at(-1) < firstCompile, 'every gate must run before the first compile');
  // The signing key is removed from the environment before any check or build runs
  // and handed only to the signing step afterwards; tauri build never signs.
  assert.ok(at("SetEnvironmentVariable($key, $null, 'Process')") < gates[0], 'the key is cleared before the first check');
  assert.doesNotMatch(script, /createUpdaterArtifacts/, 'bundling must not sign (the key would be in the build environment)');
  const bundle = at('tauri build --target $target --bundles');
  assert.ok(at("'sign-local-distribution.ps1') -Distribution $dist") > bundle, 'signing happens after bundling');
  assert.ok(at("'finalize-local-distribution.ps1') -Distribution $dist") > bundle, 'unsigned builds are finalized after bundling');
  assert.ok(at("Join-Path $dist 'SHA256SUMS.txt'") < at("Set-Content -LiteralPath (Join-Path $dist 'manifest.json')"), 'manifest.json lists the finalized assets');
});

test('CI release workflow builds with the local script and keeps the signing key out of the build step', () => {
  const workflow = read('.github/workflows/release.yml');
  const steps = workflow.split(/\n\s+- name: /).slice(1);
  const step = name => steps.find(text => text.startsWith(name)) || assert.fail(`missing step: ${name}`);
  const build = step('Build and check');
  assert.match(build, /build-tauri-local-unsigned\.ps1/);
  assert.doesNotMatch(build, /secrets\./, 'the build step must not receive any secret');
  const sign = step('Sign updater files');
  assert.match(sign, /secrets\.TAURI_SIGNING_PRIVATE_KEY/);
  assert.match(sign, /sign-local-distribution\.ps1/);
  assert.doesNotMatch(sign, /npm |cargo |build-tauri-local-unsigned/, 'the signing step runs only the signer');
  assert.match(workflow, /LLVM_MINGW_SHA256: [0-9A-F]{64}/, 'the toolchain download is pinned by checksum');
  assert.match(workflow, /vars\.ENABLE_GITHUB_RELEASE_WORKFLOW == 'true'/, 'tag pushes stay opt-in');
});

test('sign-local-distribution signs with a throwaway key and writes latest.json and SHA256SUMS', {
  skip:process.platform !== 'win32'
}, t => {
  const work = fs.mkdtempSync(path.join(os.tmpdir(), 'orbit-sign-'));
  t.after(() => fs.rmSync(work, {recursive:true, force:true}));
  const key = path.join(work, 'test.key');
  const gen = spawnSync('npx.cmd', ['tauri', 'signer', 'generate', '--ci', '-p', '""', '-w', `"${key}"`],
    {cwd:root, encoding:'utf8', windowsHide:true, timeout:120000, shell:true});
  assert.equal(gen.status, 0, gen.stderr || gen.stdout);
  const dist = path.join(work, 'local-distribution');
  fs.mkdirSync(dist);
  const nsis = path.join(work, 'Orbit Launcher_9.2.0_x64-setup.exe');
  const msi = path.join(work, 'Orbit Launcher_9.2.0_x64_en-US.msi');
  fs.writeFileSync(nsis, 'fake nsis installer');
  fs.writeFileSync(msi, 'fake msi');
  fs.writeFileSync(path.join(dist, 'Orbit-Launcher-Portable-9.2.0.zip'), 'fake zip');
  const env = {...process.env};
  for (const name of ['TAURI_SIGNING_PRIVATE_KEY', 'TAURI_SIGNING_PRIVATE_KEY_PATH', 'TAURI_SIGNING_PRIVATE_KEY_PASSWORD']) delete env[name];
  const run = spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass',
    '-File', path.join(root, 'scripts', 'windows', 'sign-local-distribution.ps1'),
    '-Distribution', dist, '-Version', '9.2.0', '-Nsis', nsis, '-Msi', msi, '-PrivateKeyPath', key, '-Repository', 'example/repo'],
  {cwd:root, encoding:'utf8', windowsHide:true, timeout:120000, env});
  assert.equal(run.status, 0, run.stderr || run.stdout);
  const signature = fs.readFileSync(path.join(dist, 'Orbit-Launcher-Setup-9.2.0.exe.sig'), 'utf8').trim();
  assert.match(Buffer.from(signature, 'base64').toString('utf8'), /version:9\.2\.0/, 'the app version is bound into the signature');
  const latest = JSON.parse(fs.readFileSync(path.join(dist, 'latest.json'), 'utf8'));
  assert.equal(latest.version, '9.2.0');
  assert.equal(latest.platforms['windows-x86_64'].signature, signature);
  assert.equal(latest.platforms['windows-x86_64'].url, 'https://github.com/example/repo/releases/download/v9.2.0/Orbit-Launcher-Setup-9.2.0.exe');
  const listed = fs.readFileSync(path.join(dist, 'SHA256SUMS.txt'), 'utf8').trim().split('\n').map(line => line.split('  ')[1]);
  assert.deepEqual(listed, ['Orbit-Launcher-Setup-9.2.0.exe', 'Orbit-Launcher-Setup-9.2.0.exe.sig', 'Orbit-Launcher-9.2.0.msi', 'Orbit-Launcher-Portable-9.2.0.zip', 'latest.json']);
});

function runFinalize(args, cwd) {
  return spawnSync('powershell.exe', ['-NoProfile', '-NonInteractive', '-ExecutionPolicy', 'Bypass',
    '-File', path.join(root, 'scripts', 'windows', 'finalize-local-distribution.ps1'), ...args],
  {encoding:'utf8', windowsHide:true, timeout:20000, cwd});
}

test('finalize-local-distribution writes absolute-path SHA256SUMS and archives older builds without deleting', {
  skip:process.platform !== 'win32'
}, t => {
  const work = fs.mkdtempSync(path.join(os.tmpdir(), 'orbit-finalize-'));
  t.after(() => fs.rmSync(work, {recursive:true, force:true}));
  const dist = path.join(work, 'local-distribution');
  const elsewhere = path.join(work, 'unrelated-cwd');
  fs.mkdirSync(path.join(dist, 'portable'), {recursive:true});
  fs.mkdirSync(elsewhere);
  const write = (name, text) => fs.writeFileSync(path.join(dist, name), text);
  for (const name of ['Orbit-Launcher-Setup-9.1.0.exe', 'Orbit-Launcher-Setup-9.1.0.exe.sig',
    'Orbit-Launcher-Portable-9.1.0.zip', 'latest.json']) write(name, `current ${name}`);
  for (const name of ['Orbit-Launcher-9.0.0.msi', 'Orbit-Launcher-Setup-9.0.0.exe', 'Orbit-Rust-0.3.0-portable.zip'])
    write(name, `older ${name}`);
  // A decoy with the current asset's name in the working directory: a relative
  // path resolved against the process directory would hash this file instead.
  fs.writeFileSync(path.join(elsewhere, 'latest.json'), 'decoy');
  fs.writeFileSync(path.join(dist, 'portable', 'orbit-launcher.exe'), 'portable');
  const msi = path.join(work, 'Orbit Launcher_9.1.0_x64_en-US.msi');
  fs.writeFileSync(msi, 'bundled msi');

  const run = runFinalize(['-Distribution', path.relative(elsewhere, dist), '-Version', '9.1.0',
    '-Msi', msi, '-Signed'], elsewhere);
  assert.equal(run.status, 0, run.stderr || run.stdout);

  const sha = file => crypto.createHash('sha256').update(fs.readFileSync(file)).digest('hex');
  const assets = ['Orbit-Launcher-Setup-9.1.0.exe', 'Orbit-Launcher-Setup-9.1.0.exe.sig',
    'Orbit-Launcher-9.1.0.msi', 'Orbit-Launcher-Portable-9.1.0.zip', 'latest.json'];
  const sums = fs.readFileSync(path.join(dist, 'SHA256SUMS.txt'));
  assert.notEqual(sums[0], 0xef, 'SHA256SUMS.txt must not start with a UTF-8 BOM');
  assert.equal(sums.toString('utf8'), assets.map(name => `${sha(path.join(dist, name))}  ${name}`).join('\n') + '\n');
  assert.equal(fs.readFileSync(path.join(dist, 'Orbit-Launcher-9.1.0.msi'), 'utf8'), 'bundled msi');
  assert.deepEqual(fs.readdirSync(path.join(dist, 'archive')).sort(),
    ['Orbit-Launcher-9.0.0.msi', 'Orbit-Launcher-Setup-9.0.0.exe', 'Orbit-Rust-0.3.0-portable.zip']);
  assert.deepEqual(fs.readdirSync(dist).filter(name => name.startsWith('Orbit-')).sort(), assets.slice(0, 4).sort());
  assert.ok(fs.existsSync(path.join(dist, 'portable', 'orbit-launcher.exe')), 'portable folder is left alone');
  assert.equal(fs.readFileSync(path.join(elsewhere, 'latest.json'), 'utf8'), 'decoy');
});

test('finalize-local-distribution fails on a missing asset and writes no checksum file', {
  skip:process.platform !== 'win32'
}, t => {
  const dist = fs.mkdtempSync(path.join(os.tmpdir(), 'orbit-finalize-missing-'));
  t.after(() => fs.rmSync(dist, {recursive:true, force:true}));
  const msi = path.join(dist, 'bundle.msi');
  fs.writeFileSync(msi, 'msi');
  fs.writeFileSync(path.join(dist, 'Orbit-Launcher-Portable-9.1.0.zip'), 'zip');
  const run = runFinalize(['-Distribution', dist, '-Version', '9.1.0', '-Msi', msi, '-Signed'], dist);
  assert.notEqual(run.status, 0);
  // PowerShell wraps error text at the console width (narrower on CI runners).
  const unwrapped = (run.stderr + run.stdout).replace(/\s*\r?\n\s*/g, '');
  assert.match(unwrapped, /Missing release asset:\s*\S*Orbit-Launcher-Setup-9\.1\.0\.exe/);
  assert.equal(fs.existsSync(path.join(dist, 'SHA256SUMS.txt')), false);
});
