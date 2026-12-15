// Type-checks the <script> blocks of the SFCs. Same ratchet shape as
// typecheck-js.mjs: the number in TYPE_ERRORS_VUE_BASELINE.txt may fall, never
// rise. vue-tsc also checks template expressions, and it offers no switch to
// report them apart from script errors, so the baseline is the combined count.
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';

const root = new URL('..', import.meta.url);
const baselineFile = new URL('../TYPE_ERRORS_VUE_BASELINE.txt', import.meta.url);
const baseline = Number(fs.readFileSync(baselineFile, 'utf8').trim());

let output = '';
try {
  output = execFileSync(
    process.execPath,
    ['node_modules/vue-tsc/bin/vue-tsc.js', '-p', 'tsconfig.vue.json', '--noEmit'],
    { cwd: root, encoding: 'utf8' },
  );
} catch (error) {
  output = `${error.stdout ?? ''}${error.stderr ?? ''}`;
}

const errors = output.split('\n').filter((line) => /error TS\d+/.test(line));
console.log(`vue type errors: ${errors.length} (baseline ${baseline})`);
for (const line of errors.slice(0, 10)) console.log(`  ${line.trim()}`);

if (errors.length > baseline) {
  console.error('New .vue type errors were added; fix them or lower the code that caused them.');
  process.exit(1);
}
