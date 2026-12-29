'use strict';

const crypto = require('node:crypto');
const fs = require('node:fs');
const https = require('node:https');
const os = require('node:os');
const path = require('node:path');
const { Transform } = require('node:stream');
const { pipeline } = require('node:stream/promises');
const { execFileSync } = require('node:child_process');
const { fileURLToPath } = require('node:url');

const MAX_REDIRECTS = 5;
const IDLE_TIMEOUT_MS = 60_000;
const MAX_ARCHIVE_BYTES = 64 * 1024 * 1024;

const TARGET_MAP = {
  'linux:x64': { target: 'x86_64-unknown-linux-gnu', ext: 'tar.gz', bin: 'rustcue' },
  'darwin:arm64': { target: 'aarch64-apple-darwin', ext: 'tar.gz', bin: 'rustcue' },
  'darwin:x64': { target: 'x86_64-apple-darwin', ext: 'tar.gz', bin: 'rustcue' },
  'win32:x64': { target: 'x86_64-pc-windows-msvc', ext: 'zip', bin: 'rustcue.exe' },
};

function resolveTarget(platform = process.platform, arch = process.arch) {
  const key = `${platform}:${arch}`;
  const entry = TARGET_MAP[key];
  if (!entry) {
    const supported = Object.keys(TARGET_MAP).join(', ');
    throw new Error(
      `Unsupported platform/architecture (${key}). ` +
        `Prebuilt rustcue releases are available for: ${supported}. ` +
        `Build from source instead: cargo install --git https://github.com/louisdibiasi/rustcue --tag v${readVersion()} rustcue`
    );
  }
  return entry;
}

function readVersion() {
  const pkgPath = path.join(__dirname, '..', 'package.json');
  const pkg = JSON.parse(fs.readFileSync(pkgPath, 'utf8'));
  return pkg.version;
}

function archiveName(version, entry) {
  return `rustcue-v${version}-${entry.target}.${entry.ext}`;
}

function defaultBaseUrl(version) {
  return `https://github.com/louisdibiasi/rustcue/releases/download/v${version}`;
}

function parseSha256Sums(content, filename) {
  const lines = content.split(/\r?\n/);
  for (const rawLine of lines) {
    const line = rawLine.trim();
    if (!line) continue;
    // Matches standard `sha256sum` output: "<64 hex>  <file>" or "<64 hex> *<file>"
    const match = /^([0-9a-fA-F]{64}) [ *](.+)$/.exec(line);
    if (!match) {
      throw new Error(`Malformed line in SHA256SUMS: ${line}`);
    }
    const [, hash, file] = match;
    if (file === filename) {
      return hash.toLowerCase();
    }
  }
  throw new Error(`Checksum entry for ${filename} not found in SHA256SUMS`);
}

async function sha256File(filePath) {
  const hash = crypto.createHash('sha256');
  for await (const chunk of fs.createReadStream(filePath)) {
    hash.update(chunk);
  }
  return hash.digest('hex');
}

function verifyDigest(actualHex, expectedHex, filename) {
  const normalizedActual = actualHex.toLowerCase();
  const normalizedExpected = expectedHex.toLowerCase();
  if (!/^[0-9a-f]{64}$/.test(normalizedActual) || !/^[0-9a-f]{64}$/.test(normalizedExpected)) {
    throw new Error(`Invalid SHA-256 format while verifying ${filename}`);
  }
  const actualBuf = Buffer.from(normalizedActual, 'hex');
  const expectedBuf = Buffer.from(normalizedExpected, 'hex');
  if (actualBuf.length !== expectedBuf.length || !crypto.timingSafeEqual(actualBuf, expectedBuf)) {
    throw new Error(
      `SHA-256 mismatch for ${filename}: expected ${normalizedExpected}, got ${normalizedActual}`
    );
  }
}

function assertSafeUrl(rawUrl, allowFile = false) {
  const parsed = new URL(rawUrl);
  if (parsed.protocol === 'https:') return parsed;
  if (allowFile && parsed.protocol === 'file:') return parsed;
  throw new Error(`Refusing insecure or unsupported URL protocol: ${parsed.protocol} (${rawUrl})`);
}

function archiveLimitError(maxBytes) {
  return new Error(`Compressed archive exceeds the ${maxBytes}-byte download limit`);
}

async function saveArchive(source, destPath, maxBytes) {
  let bytes = 0;
  const limit = new Transform({
    transform(chunk, encoding, callback) {
      bytes += chunk.length;
      if (bytes > maxBytes) {
        callback(archiveLimitError(maxBytes));
      } else {
        callback(null, chunk);
      }
    },
  });
  let ownsDestination = false;
  const output = fs.createWriteStream(destPath, { flags: 'wx' });
  output.once('open', () => { ownsDestination = true; });
  try {
    await pipeline(source, limit, output);
  } catch (err) {
    // The pipeline has closed the file stream. Only remove a file we created.
    if (ownsDestination) await fs.promises.rm(destPath, { force: true });
    throw err;
  }
}

async function downloadToFile(rawUrl, destPath, {
  allowFile = false,
  redirectsLeft = MAX_REDIRECTS,
  maxBytes = MAX_ARCHIVE_BYTES,
} = {}) {
  const parsed = assertSafeUrl(rawUrl, allowFile);
  if (parsed.protocol === 'file:') {
    const srcPath = fileURLToPath(parsed);
    const stat = await fs.promises.stat(srcPath);
    if (!stat.isFile()) throw new Error('Local archive mirror must point to a regular file');
    if (stat.size > maxBytes) throw archiveLimitError(maxBytes);
    return saveArchive(fs.createReadStream(srcPath), destPath, maxBytes);
  }

  return new Promise((resolve, reject) => {
    let response;
    const req = https.get(
      parsed,
      { headers: { 'User-Agent': `rustcue-npm/${readVersion()}` } },
      (res) => {
        response = res;
        const status = res.statusCode || 0;
        if (status >= 300 && status < 400 && res.headers.location) {
          res.destroy();
          if (redirectsLeft <= 0) {
            reject(new Error(`Too many redirects while downloading ${rawUrl}`));
            return;
          }
          try {
            const nextUrl = new URL(res.headers.location, parsed);
            // Never allow redirects to downgrade from HTTPS to HTTP or file:.
            resolve(downloadToFile(nextUrl, destPath, { redirectsLeft: redirectsLeft - 1, maxBytes }));
          } catch (err) {
            reject(err);
          }
          return;
        }

        if (status !== 200) {
          res.destroy();
          reject(new Error(`Download failed (${status}) for ${rawUrl}`));
          return;
        }

        const length = res.headers['content-length'];
        if (/^\d+$/.test(length) && Number(length) > maxBytes) {
          res.destroy();
          reject(archiveLimitError(maxBytes));
          return;
        }
        resolve(saveArchive(res, destPath, maxBytes));
      }
    );

    req.on('error', (err) => {
      if (response && !response.destroyed) response.destroy(err);
      if (!response) reject(err);
    });
    req.setTimeout?.(IDLE_TIMEOUT_MS, () => req.destroy(new Error(`Download timed out for ${rawUrl}`)));
  });
}

function extractBinary(archivePath, vendorDir, entry, tempDir) {
  const extractDir = path.join(tempDir, 'extracted');
  fs.mkdirSync(extractDir, { recursive: true });
  // tar is given no directory paths, only a name relative to its working folder: GNU tar reads
  // "C:\\..." as a remote host and mangles backslashes.
  const extractWithTar = () =>
    execFileSync('tar', ['-xf', path.relative(extractDir, archivePath).replace(/\\/g, '/'), entry.bin], {
      cwd: extractDir,
      stdio: 'pipe',
    });

  if (entry.ext === 'tar.gz') {
    extractWithTar();
  } else if (entry.ext === 'zip') {
    try {
      // The bsdtar built into Windows 10 and 11 reads zip archives; GNU tar does not.
      extractWithTar();
    } catch {
      execFileSync(
        'powershell.exe',
        [
          '-NoProfile',
          '-NonInteractive',
          '-Command',
          'Expand-Archive -LiteralPath $env:RUSTCUE_ZIP -DestinationPath $env:RUSTCUE_DEST -Force',
        ],
        {
          stdio: 'pipe',
          env: { ...process.env, RUSTCUE_ZIP: archivePath, RUSTCUE_DEST: extractDir },
        }
      );
    }
  } else {
    throw new Error(`Unsupported archive extension: ${entry.ext}`);
  }

  const extracted = path.join(extractDir, entry.bin);
  if (!fs.existsSync(extracted)) {
    throw new Error(`Expected binary ${entry.bin} was not found after extracting ${archivePath}`);
  }

  fs.mkdirSync(vendorDir, { recursive: true });
  const targetBinPath = path.join(vendorDir, entry.bin);
  fs.copyFileSync(extracted, targetBinPath);
  if (process.platform !== 'win32') {
    fs.chmodSync(targetBinPath, 0o755);
  }
  return targetBinPath;
}

// The digests travel inside the npm package, so whoever serves the archive cannot also vouch for it.
function readChecksums() {
  return JSON.parse(fs.readFileSync(path.join(__dirname, '..', 'checksums.json'), 'utf8'));
}

function hasDigest(checksums, file) {
  return /^[0-9a-f]{64}$/.test(checksums[file] || '');
}

async function install({
  version = readVersion(),
  platform = process.platform,
  arch = process.arch,
  baseUrl = process.env.RUSTCUE_BINARY_URL_BASE || defaultBaseUrl(version),
  vendorDir = path.join(__dirname, '..', 'vendor'),
  allowFileBase = Boolean(process.env.RUSTCUE_BINARY_URL_BASE),
  checksums = readChecksums(),
} = {}) {
  const entry = resolveTarget(platform, arch);
  const file = archiveName(version, entry);
  if (!hasDigest(checksums, file)) {
    throw new Error(`This package has no SHA-256 digest for ${file}; refusing to install it`);
  }
  const archiveUrl = `${baseUrl.replace(/\/+$/, '')}/${file}`;

  const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'rustcue-npm-'));
  const archivePath = path.join(tempDir, file);

  try {
    await downloadToFile(archiveUrl, archivePath, { allowFile: allowFileBase });
    const actualHash = await sha256File(archivePath);
    verifyDigest(actualHash, checksums[file], file);

    const binaryPath = extractBinary(archivePath, vendorDir, entry, tempDir);
    return { binaryPath, file, sha256: actualHash };
  } finally {
    fs.rmSync(tempDir, { recursive: true, force: true });
  }
}

async function main() {
  if (process.env.RUSTCUE_SKIP_DOWNLOAD === '1') {
    console.log('RUSTCUE_SKIP_DOWNLOAD=1 set; skipping rustcue binary download.');
    return;
  }
  const result = await install();
  console.log(`Installed ${result.file} (sha256 verified: ${result.sha256})`);
}

if (require.main === module) {
  main().catch((err) => {
    console.error(`rustcue install failed: ${err.message}`);
    process.exit(1);
  });
}

module.exports = {
  TARGET_MAP,
  archiveName,
  assertSafeUrl,
  defaultBaseUrl,
  downloadToFile,
  extractBinary,
  hasDigest,
  install,
  parseSha256Sums,
  resolveTarget,
  sha256File,
  verifyDigest,
};
