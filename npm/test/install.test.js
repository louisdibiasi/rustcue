'use strict';

const assert = require('node:assert/strict');
const crypto = require('node:crypto');
const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const https = require('node:https');
const { EventEmitter } = require('node:events');
const { PassThrough } = require('node:stream');
const { execFileSync } = require('node:child_process');
const { pathToFileURL } = require('node:url');

const {
  archiveName,
  assertSafeUrl,
  downloadToFile,
  install,
  parseSha256Sums,
  resolveTarget,
  verifyDigest,
} = require('../scripts/install.js');
const { checksumsFromSums, missingDigests } = require('../scripts/checksums.js');

const SAMPLE_SUMS = [
  '0dcdefe7355ddb8187bb22f956a95cf6cbaff2d662c7d52c41e547ad50a1f09a  rustcue-v0.4.0-aarch64-apple-darwin.tar.gz',
  '9230f655e2ceea43ab26453f4ff9bb7b978ad6ee7f9f6bb0adb238d946c85b22  rustcue-v0.4.0-x86_64-apple-darwin.tar.gz',
  'cfa4e101492166109323d92ae562435d0aa719d8165012f02898f433a4a798ba  rustcue-v0.4.0-x86_64-unknown-linux-gnu.tar.gz',
  'ccefdf29d57b401758c90c4dc25532c18865d894ca84486ef14516e2b49dcd1d *rustcue-v0.4.0-x86_64-pc-windows-msvc.zip',
].join('\n');

test('resolveTarget maps supported platforms and rejects unsupported ones', () => {
  assert.equal(resolveTarget('linux', 'x64').target, 'x86_64-unknown-linux-gnu');
  assert.equal(resolveTarget('darwin', 'arm64').target, 'aarch64-apple-darwin');
  assert.equal(resolveTarget('darwin', 'x64').target, 'x86_64-apple-darwin');
  assert.equal(resolveTarget('win32', 'x64').target, 'x86_64-pc-windows-msvc');
  assert.throws(() => resolveTarget('linux', 'arm64'), /Unsupported platform\/architecture/);
});

test('archiveName matches release workflow naming', () => {
  const entry = resolveTarget('linux', 'x64');
  assert.equal(archiveName('0.4.0', entry), 'rustcue-v0.4.0-x86_64-unknown-linux-gnu.tar.gz');
});

test('parseSha256Sums parses text and binary mode entries', () => {
  assert.equal(
    parseSha256Sums(SAMPLE_SUMS, 'rustcue-v0.4.0-x86_64-unknown-linux-gnu.tar.gz'),
    'cfa4e101492166109323d92ae562435d0aa719d8165012f02898f433a4a798ba'
  );
  assert.equal(
    parseSha256Sums(SAMPLE_SUMS, 'rustcue-v0.4.0-x86_64-pc-windows-msvc.zip'),
    'ccefdf29d57b401758c90c4dc25532c18865d894ca84486ef14516e2b49dcd1d'
  );
});

test('parseSha256Sums rejects missing or malformed lines', () => {
  assert.throws(() => parseSha256Sums(SAMPLE_SUMS, 'missing.tar.gz'), /not found/);
  assert.throws(() => parseSha256Sums('not-a-valid-line', 'rustcue.tar.gz'), /Malformed/);
});

test('verifyDigest accepts matching digest and rejects mismatch', () => {
  const hash = 'cfa4e101492166109323d92ae562435d0aa719d8165012f02898f433a4a798ba';
  assert.doesNotThrow(() => verifyDigest(hash, hash.toUpperCase(), 'test.tar.gz'));
  assert.throws(() => verifyDigest(hash, '0'.repeat(64), 'test.tar.gz'), /SHA-256 mismatch/);
});

test('assertSafeUrl blocks HTTP and blocks file URLs unless allowed', () => {
  assert.doesNotThrow(() => assertSafeUrl('https://github.com/louisdibiasi/rustcue'));
  assert.throws(() => assertSafeUrl('http://github.com/louisdibiasi/rustcue'), /insecure/);
  assert.throws(() => assertSafeUrl('file:///tmp/test'), /unsupported/);
  assert.doesNotThrow(() => assertSafeUrl('file:///tmp/test', true));
});

const TARGETS = [
  'x86_64-unknown-linux-gnu.tar.gz',
  'aarch64-apple-darwin.tar.gz',
  'x86_64-apple-darwin.tar.gz',
  'x86_64-pc-windows-msvc.zip',
];
const LINUX_ARCHIVE = `rustcue-v0.4.0-${TARGETS[0]}`;

test('release checks crate versions before publishing the GitHub release', () => {
  const workflow = fs.readFileSync(path.join(__dirname, '..', '..', '.github', 'workflows', 'release.yml'), 'utf8');
  const packageJob = workflow.split('\n  package:')[1].split('\n  release:')[0];
  const releaseJob = workflow.split('\n  release:')[1].split('\n  crates:')[0];
  assert.match(packageJob, /cargo \+stable pkgid -p rustcue\b/);
  assert.match(packageJob, /cargo \+stable pkgid -p rustcue-core\b/);
  assert.match(releaseJob, /needs: \[build, audio-test, package\]/);
});

// A release folder holding a Linux archive, its real digest and a matching SHA256SUMS.
function fixtureRelease(t) {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'rustcue-test-'));
  t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));
  const releaseDir = path.join(tmp, 'release');
  fs.mkdirSync(releaseDir);
  fs.writeFileSync(path.join(tmp, 'rustcue'), 'a fake binary\n');
  execFileSync('tar', ['-czf', `release/${LINUX_ARCHIVE}`, 'rustcue'], { cwd: tmp });
  const archive = fs.readFileSync(path.join(releaseDir, LINUX_ARCHIVE));
  const digest = crypto.createHash('sha256').update(archive).digest('hex');
  fs.writeFileSync(path.join(releaseDir, 'SHA256SUMS'), `${digest}  ${LINUX_ARCHIVE}\n`);
  return {
    digest,
    vendorDir: path.join(tmp, 'vendor'),
    options: {
      version: '0.4.0',
      platform: 'linux',
      arch: 'x64',
      baseUrl: pathToFileURL(releaseDir).toString(),
      vendorDir: path.join(tmp, 'vendor'),
      allowFileBase: true,
    },
  };
}

test('install accepts an archive that matches the digest in the package', async (t) => {
  const release = fixtureRelease(t);
  const installed = await install({ ...release.options, checksums: { [LINUX_ARCHIVE]: release.digest } });
  assert.equal(installed.sha256, release.digest);
  assert.ok(fs.existsSync(installed.binaryPath));
});

test('install trusts the package digest, not the SHA256SUMS next to the archive', async (t) => {
  const release = fixtureRelease(t);
  await assert.rejects(
    install({ ...release.options, checksums: { [LINUX_ARCHIVE]: 'a'.repeat(64) } }),
    /SHA-256 mismatch/
  );
  assert.equal(fs.existsSync(release.vendorDir), false);
});

test('install refuses to run when the package has no digest for the archive', async (t) => {
  const release = fixtureRelease(t);
  for (const checksums of [{}, { [LINUX_ARCHIVE]: 'not a digest' }]) {
    await assert.rejects(install({ ...release.options, checksums }), /no SHA-256 digest/);
  }
  assert.equal(fs.existsSync(release.vendorDir), false);
});

test('checksumsFromSums keeps exactly the four release archives', () => {
  const sums = TARGETS.map((t, n) => `${String(n).repeat(64)}  rustcue-v0.4.0-${t}`).join('\n');
  const checksums = checksumsFromSums(sums, '0.4.0');
  assert.deepEqual(Object.keys(checksums).sort(), TARGETS.map((t) => `rustcue-v0.4.0-${t}`).sort());
  assert.throws(() => checksumsFromSums(sums, '0.5.0'), /not found/);
});

test('missingDigests names every archive the package cannot verify', () => {
  assert.equal(missingDigests({}, '0.5.0').length, 4);
  const sums = TARGETS.map((t) => `${'b'.repeat(64)}  rustcue-v0.5.0-${t}`).join('\n');
  assert.deepEqual(missingDigests(checksumsFromSums(sums, '0.5.0'), '0.5.0'), []);
});

test('downloadToFile rejects when the connection drops mid-download', async (t) => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'rustcue-test-'));
  t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));
  t.mock.method(https, 'get', (url, options, onResponse) => {
    const response = new PassThrough();
    response.statusCode = 200;
    response.headers = {};
    setImmediate(() => {
      onResponse(response);
      response.write('partial');
      response.destroy(new Error('connection lost'));
    });
    return new EventEmitter();
  });

  const outcome = await Promise.race([
    downloadToFile('https://example.test/file', path.join(tmp, 'file')).then(
      () => 'resolved',
      (err) => err.message
    ),
    new Promise((resolve) => setTimeout(resolve, 2000, 'never settled')),
  ]);

  assert.match(outcome, /connection lost/);
  assert.equal(fs.existsSync(path.join(tmp, 'file')), false);
});

test('download bounds declared and actual bytes, including after redirects', async (t) => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'rustcue-test-'));
  t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));
  const dest = path.join(tmp, 'archive');
  let headers;
  let chunks;
  t.mock.method(https, 'get', (url, options, onResponse) => {
    const response = new PassThrough();
    const redirects = url.pathname === '/redirect';
    response.statusCode = redirects ? 302 : 200;
    response.headers = redirects ? { location: '/archive' } : headers;
    setImmediate(() => {
      onResponse(response);
      for (const chunk of chunks) response.write(chunk);
      response.end();
    });
    return new EventEmitter();
  });
  const download = () => downloadToFile('https://example.test/redirect', dest, { maxBytes: 4 });
  for (headers of [{}, { 'content-length': '2' }, { 'content-length': '5' }]) {
    chunks = ['ab', 'cd', 'e'];
    await assert.rejects(download(), /archive.*limit/i);
    assert.equal(fs.existsSync(dest), false);
  }
  headers = { 'content-length': '4' };
  chunks = ['ab', 'cd'];
  await download();
  assert.equal(fs.readFileSync(dest, 'utf8'), 'abcd');
  await assert.rejects(download(), /EEXIST/);
  assert.equal(fs.readFileSync(dest, 'utf8'), 'abcd');
});

test('download bounds opt-in file mirrors', async (t) => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'rustcue-test-'));
  t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));
  const dest = path.join(tmp, 'download');
  const source = path.join(tmp, 'archive');
  fs.writeFileSync(source, 'abcd');
  const url = pathToFileURL(source);
  await assert.rejects(async () => downloadToFile(url, dest), /unsupported/);
  await assert.rejects(downloadToFile(url, dest, { allowFile: true, maxBytes: 3 }), /archive.*limit/i);
  assert.equal(fs.existsSync(dest), false);
  await downloadToFile(url, dest, { allowFile: true, maxBytes: 4 });
  assert.equal(fs.readFileSync(dest, 'utf8'), 'abcd');
});
