// Each mode runs in the caller's working directory, never in the source tree.
import { spawn, spawnSync } from 'node:child_process';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';

function command(file, args) {
  const { status, error } = spawnSync(file, args, { stdio: 'inherit' });
  if (error) throw error;
  if (status !== 0) process.exit(status ?? 1);
}

export function cmake() {
  if (spawnSync('cmake', ['--version']).status === 0) return 'cmake';
  if (process.platform !== 'win32') throw Error('CMake not found on PATH');
  const vswhere = join(process.env['ProgramFiles(x86)'], 'Microsoft Visual Studio', 'Installer', 'vswhere.exe');
  const result = spawnSync(vswhere, [
    '-latest', '-products', '*', '-requires', 'Microsoft.VisualStudio.Component.VC.CMake.Project',
    '-find', 'Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin/cmake.exe',
  ], { encoding: 'utf8' });
  if (!result.stdout?.trim()) throw Error('Install CMake or the Visual Studio CMake tools');
  return result.stdout.trim();
}

const [mode, timeout = '120000'] = process.argv.slice(2);
if (import.meta.main) switch (mode) {
  case 'build': {
    const tool = cmake();
    command(tool, ['-S', import.meta.dirname, '-B', 'build']);
    command(tool, ['--build', 'build', '--config', 'Release']);
    break;
  }
  case 'fail':
    console.error('Expected error <script>alert("unsafe")</script>');
    process.exitCode = 17;
    break;
  case 'tree': {
    console.log(`PARENT_PID=${process.pid}`);
    const child = spawn(process.execPath, [fileURLToPath(import.meta.url), 'sleep', timeout], { stdio: 'inherit' });
    child.on('exit', code => { process.exitCode = code ?? 1; });
    break;
  }
  case 'sleep':
    console.log(`CHILD_PID=${process.pid}`);
    setTimeout(() => console.log('Child timed out without cancellation'), Number(timeout));
    break;
  default:
    throw Error('Expected build, fail or tree');
}
