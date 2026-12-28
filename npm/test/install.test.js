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

test('install verifies local fixture archive and rejects tampered checksum', async () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'rustcue-test-'));
  try {
    const payloadDir = path.join(tmp, 'payload');
    const releaseDir = path.join(tmp, 'release');
    const vendorDir = path.join(tmp, 'vendor');
    fs.mkdirSync(payloadDir, { recursive: true });
    fs.mkdirSync(releaseDir, { recursive: true });

    fs.writeFileSync(path.join(payloadDir, 'rustcue'), '#!/bin/sh\necho "rustcue 0.4.0"\n', { mode: 0o755 });
    const file = 'rustcue-v0.4.0-x86_64-unknown-linux-gnu.tar.gz';
    const archivePath = path.join(releaseDir, file);
    execFileSync('tar', ['-czf', file, '-C', payloadDir, 'rustcue'], { cwd: releaseDir });

    const realHash = crypto.createHash('sha256').update(fs.readFileSync(archivePath)).digest('hex');
    fs.writeFileSync(path.join(releaseDir, 'SHA256SUMS'), `${realHash}  ${file}\n`);

    const installed = await install({
      version: '0.4.0',
      platform: 'linux',
      arch: 'x64',
      baseUrl: pathToFileURL(releaseDir).toString(),
      vendorDir,
      allowFileBase: true,
    });
    assert.equal(installed.sha256, realHash);
    assert.ok(fs.existsSync(installed.binaryPath));

    const badVendor = path.join(tmp, 'vendor-bad');
    fs.writeFileSync(path.join(releaseDir, 'SHA256SUMS'), `${'a'.repeat(64)}  ${file}\n`);
    await assert.rejects(
      () =>
        install({
          version: '0.4.0',
          platform: 'linux',
          arch: 'x64',
          baseUrl: pathToFileURL(releaseDir).toString(),
          vendorDir: badVendor,
          allowFileBase: true,
        }),
      /SHA-256 mismatch/
    );
    assert.equal(fs.existsSync(path.join(badVendor, 'rustcue')), false);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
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
});
