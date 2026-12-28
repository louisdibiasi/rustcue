#!/usr/bin/env node
'use strict';

const fs = require('node:fs');
const path = require('node:path');
const { spawnSync } = require('node:child_process');

const binName = process.platform === 'win32' ? 'rustcue.exe' : 'rustcue';
const binPath = path.join(__dirname, '..', 'vendor', binName);

if (!fs.existsSync(binPath)) {
  const installer = path.join(__dirname, '..', 'scripts', 'install.js');
  console.error(
    `rustcue binary is not installed at ${binPath}.\n` +
      `If you installed with --ignore-scripts or RUSTCUE_SKIP_DOWNLOAD=1, run:\n` +
      `  node "${installer}"\n` +
      `Or download a release from https://github.com/louisdibiasi/rustcue/releases`
  );
  process.exit(1);
}

const result = spawnSync(binPath, process.argv.slice(2), {
  stdio: 'inherit',
  windowsHide: true,
});

if (result.error) {
  console.error(`Failed to execute rustcue: ${result.error.message}`);
  process.exit(1);
}

if (result.signal) {
  process.kill(process.pid, result.signal);
}

process.exit(result.status === null ? 1 : result.status);
