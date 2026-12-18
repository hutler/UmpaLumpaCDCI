// Trusted release workstation only. Sign the four local executables after testing them.
import { createHash, createPrivateKey, createPublicKey, generateKeyPairSync, sign } from 'node:crypto';
import { execFileSync } from 'node:child_process';
import { existsSync, lstatSync, readFileSync, realpathSync, writeFileSync } from 'node:fs';
import { basename, dirname, isAbsolute, join, relative, resolve, sep } from 'node:path';

const windows = process.platform === 'win32';
function protect(bytes, action) {
  if (!windows) return bytes;
  // No key material in process arguments, log output or the repository.
  const powershell = join(process.env.SystemRoot, 'System32/WindowsPowerShell/v1.0/powershell.exe');
  const program = [
    '$ErrorActionPreference="Stop"',
    'Add-Type -AssemblyName System.Security',
    '$inputBytes=[Convert]::FromBase64String([Console]::In.ReadToEnd())',
    '$scope=[Security.Cryptography.DataProtectionScope]::CurrentUser',
    '$bytes=[Security.Cryptography.ProtectedData]::' + action + '($inputBytes,$null,$scope)',
    '[Console]::Out.Write([Convert]::ToBase64String($bytes))',
  ].join(';');
  const encoded = execFileSync(powershell, ['-NoProfile', '-NonInteractive', '-Command', program], {
    input: bytes.toString('base64'),
    encoding: 'utf8',
    windowsHide: true,
    timeout: 30000,
  });
  return Buffer.from(encoded, 'base64');
}

function keyLocation(file) {
  const parent = realpathSync(dirname(resolve(file)));
  for (let dir = parent; ; dir = dirname(dir)) {
    if (existsSync(join(dir, '.git'))) throw Error('Store the signing key outside Git');
    if (dir === dirname(dir)) break;
  }
  return join(parent, basename(file));
}

function create(file) {
  const { privateKey } = generateKeyPairSync('ed25519');
  const bytes = privateKey.export({ format: 'der', type: 'pkcs8' });
  writeFileSync(file, protect(bytes, 'Protect'), { flag: 'wx', mode: 0o600 });
  return privateKey;
}

function read(file) {
  const stat = lstatSync(file);
  if (!stat.isFile() || stat.nlink !== 1 || (!windows && stat.mode & 0o077))
    throw Error('Use a regular unshared signing key with private permissions');
  const key = createPrivateKey({
    key: protect(readFileSync(file), 'Unprotect'),
    format: 'der',
    type: 'pkcs8',
  });
  if (key.asymmetricKeyType !== 'ed25519') throw Error('Expected Ed25519 key');
  return key;
}

function hash(file) {
  return createHash('sha256').update(readFileSync(file)).digest('hex');
}

function seal(key, root) {
  const platform = windows ? 'windows' : process.platform;
  const arch = { x64: 'x86_64', arm64: 'aarch64' }[process.arch];
  if (!arch || !['windows', 'linux'].includes(platform)) throw Error('Unsupported release target');
  let version;
  const files = {};
  for (const name of ['smelter', 'smelter-agent', 'smelter-game', 'smelter-setup']) {
    const binary = name + (windows ? '.exe' : '');
    const path = join(root, binary);
    if (!lstatSync(path).isFile()) throw Error('Expected a regular ' + binary);
    const output = execFileSync(path, ['--version'], {
      windowsHide: true,
      encoding: 'utf8',
      timeout: 15000,
    }).trim();
    const [label, number] = output.split(' ');
    if (label !== name || !/^\d+\.\d+\.\d+$/.test(number) || (version && number !== version))
      throw Error('Unexpected or mixed package versions: ' + output);
    version = number;
    files[binary] = hash(path);
  }
  const bytes = Buffer.from(
    JSON.stringify(
      {
        format: 1,
        protocol: '1',
        platform: platform + '-' + arch,
        version: version.split('.').map(Number),
        build: Date.now(),
        schema: 9,
        files,
      },
      null,
      2,
    ) + '\n',
  );
  writeFileSync(join(root, 'release.json'), bytes, { flag: 'wx' });
  writeFileSync(join(root, 'release.sig'), sign(null, bytes, key), { flag: 'wx' });
  console.log('setup SHA-256', files[windows ? 'smelter-setup.exe' : 'smelter-setup']);
}

const [action, file, dir, ...extra] = process.argv.slice(2);
if (!file || extra.length || !['keygen', 'sign'].includes(action) || !!dir !== (action === 'sign')) {
  throw Error('Usage: keygen KEY_PATH or sign KEY_PATH PACKAGE_DIRECTORY');
}
const location = keyLocation(file);
if (dir) {
  const root = realpathSync(dir);
  const rel = relative(root, location);
  if (!(rel.startsWith('..' + sep) || isAbsolute(rel)))
    throw Error('Private key cannot be inside the release package');
}
const key = action === 'keygen' ? create(location) : read(location);
const pub = createPublicKey(key).export({ format: 'jwk' });
console.log('Ed25519 public key', Buffer.from(pub.x, 'base64url').toString('hex'));
if (dir) seal(key, realpathSync(dir));
