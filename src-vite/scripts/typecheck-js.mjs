// The JavaScript half of the tree is type-checked by `tsconfig.jscheck.json`
// (checkJs, strict minus noImplicitAny). This ratchet records how many errors
// remain: the number may go down, never up, so new code cannot quietly add
// untyped mistakes while the backlog is being worked off.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';

const root = new URL('..', import.meta.url);
const baselineFile = new URL('../TYPE_ERRORS_BASELINE.txt', import.meta.url);
const baseline = Number(fs.readFileSync(baselineFile, 'utf8').trim());

let output = '';
try {
  output = execFileSync(
    process.execPath,
    ['node_modules/typescript/bin/tsc', '-p', 'tsconfig.jscheck.json'],
    { cwd: root, encoding: 'utf8' },
  );
} catch (error) {
  output = `${error.stdout ?? ''}${error.stderr ?? ''}`;
}

const errors = output.split('\n').filter((line) => /error TS\d+/.test(line));
console.log(`javascript type errors: ${errors.length} (baseline ${baseline})`);
for (const line of errors.slice(0, 10)) console.log(`  ${line.trim()}`);

if (errors.length > baseline) {
  console.error('New JavaScript type errors were added; fix them or update the code deliberately.');
  process.exit(1);
}
