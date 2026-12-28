'use strict';

// Writes checksums.json, the digests install.js checks downloads against. Run before publishing:
//   node scripts/checksums.js                     reads SHA256SUMS of the matching GitHub release
//   node scripts/checksums.js path/to/SHA256SUMS  reads a local copy
//   node scripts/checksums.js --check             fails if any digest is missing

const fs = require('node:fs');
const os = require('node:os');
const path = require('node:path');
const {
  TARGET_MAP,
  archiveName,
  defaultBaseUrl,
  downloadToFile,
  hasDigest,
  parseSha256Sums,
} = require('./install.js');
const { version } = require('../package.json');

const CHECKSUMS_PATH = path.join(__dirname, '..', 'checksums.json');

function archiveNames(forVersion) {
  return Object.values(TARGET_MAP).map((entry) => archiveName(forVersion, entry));
}

function checksumsFromSums(sums, forVersion) {
  return Object.fromEntries(archiveNames(forVersion).map((file) => [file, parseSha256Sums(sums, file)]));
}

function missingDigests(checksums, forVersion) {
  return archiveNames(forVersion).filter((file) => !hasDigest(checksums, file));
}

async function readSums(localPath) {
  if (localPath) return fs.readFileSync(localPath, 'utf8');
  const tempDir = fs.mkdtempSync(path.join(os.tmpdir(), 'rustcue-sums-'));
  try {
    const sumsPath = path.join(tempDir, 'SHA256SUMS');
    await downloadToFile(`${defaultBaseUrl(version)}/SHA256SUMS`, sumsPath);
    return fs.readFileSync(sumsPath, 'utf8');
  } finally {
    fs.rmSync(tempDir, { recursive: true, force: true });
  }
}

async function main(argument) {
  if (argument === '--check') {
    const missing = missingDigests(JSON.parse(fs.readFileSync(CHECKSUMS_PATH, 'utf8')), version);
    if (missing.length > 0) {
      throw new Error(`checksums.json has no digest for: ${missing.join(', ')}`);
    }
    return;
  }
  const checksums = checksumsFromSums(await readSums(argument), version);
  fs.writeFileSync(CHECKSUMS_PATH, `${JSON.stringify(checksums, null, 2)}\n`);
  process.stdout.write(`Wrote digests for ${version} to ${CHECKSUMS_PATH}\n`);
}

if (require.main === module) {
  main(process.argv[2]).catch((err) => {
    process.stderr.write(`checksums: ${err.message}\n`);
    process.exit(1);
  });
}

module.exports = { checksumsFromSums, missingDigests };
