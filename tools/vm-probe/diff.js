// Differential test: run two .sb3 files in the real Scratch VM and compare the
// observable state after the same number of steps.
//
// usage: node diff.js a.sb3 b.sb3 [--steps 60] [--ignore name,name] [--normalise]
//
// This is the evidence behind "the optimizer preserves semantics": build once with
// the optimizer, once without, and require identical variables, lists and sprite state.
// Anything that differs is either a wrong fold or an order-of-evaluation bug.

const fs = require('fs');
const JSZip = require('jszip');
const VirtualMachine = require('scratch-vm');
const ScratchStorage = require('scratch-storage').ScratchStorage;

const args = process.argv.slice(2);
const files = [];
for (let i = 0; i < args.length; i += 1) {
  if (args[i] === '--steps' || args[i] === '--ignore') {
    i += 1;
    continue;
  }
  if (args[i].startsWith('--')) continue;
  files.push(args[i]);
}
const steps = numberOption('--steps', 60);
const normalise = args.includes('--normalise');

const ignore = new Set(
  (option('--ignore') || '')
    .split(',')
    .map((name) => name.trim())
    .filter(Boolean),
);

if (files.length !== 2) {
  console.error('usage: node diff.js a.sb3 b.sb3 [--steps 60] [--ignore name,name]');
  process.exit(2);
}

function option(flag) {
  const index = args.indexOf(flag);
  return index === -1 ? undefined : args[index + 1];
}

function numberOption(flag, fallback) {
  const value = Number.parseInt(option(flag) ?? '', 10);
  return Number.isFinite(value) ? value : fallback;
}

async function open(file) {
  const zip = await JSZip.loadAsync(fs.readFileSync(file));
  const project = JSON.parse(await zip.file('project.json').async('string'));
  // `wait` reads the wall clock, which makes two sequentially-run VMs disagree on a loaded
  // machine. Turn every wait into a zero-duration yield (one frame) so the number of
  // iterations is a function of the step count, not the runner. The rewrite is identical
  // for both projects, so the comparison stays fair.
  for (const target of project.targets ?? []) {
    for (const block of Object.values(target.blocks ?? {})) {
      if (block.opcode === 'control_wait') {
        block.inputs.DURATION = [1, [4, '0']];
      }
    }
  }
  zip.file('project.json', JSON.stringify(project));

  const vm = new VirtualMachine();
  vm.attachStorage(new ScratchStorage());
  await vm.loadProject(await zip.generateAsync({ type: 'nodebuffer' }));
  // `start()` installs the runtime state the manual `_step` loop expects; without it the
  // green-flag threads never advance and the comparison is vacuously equal.
  vm.start();
  return vm;
}

async function runPair(leftFile, rightFile) {
  const left = await open(leftFile);
  const right = await open(rightFile);
  left.greenFlag();
  right.greenFlag();
  for (let i = 0; i < steps; i += 1) {
    left.runtime._step();
    right.runtime._step();
  }
  const snapshots = [capture(left), capture(right)];
  left.stopAll();
  right.stopAll();
  return snapshots;
}

function capture(vm) {
  const targets = {};
  for (const target of vm.runtime.targets) {
    if (!target) continue;
    const key = `${target.getName()}${target.isStage ? ' [stage]' : ''}`;
    const state = { variables: {}, x: target.x, y: target.y, direction: target.direction, costume: target.currentCostume };
    for (const id of Object.keys(target.variables)) {
      const variable = target.variables[id];
      // Compiler temporaries (inlining arguments) are not program state.
      if (variable.name.startsWith('__heddle_')) continue;
      const name = normalise ? variable.name.replace(/[^A-Za-z0-9_]/g, '_') : variable.name;
      if (variable.type === 'list') {
        state.variables[`list ${name}`] = variable.value.map(String);
      } else {
        state.variables[`var ${name}`] = String(variable.value);
      }
    }
    targets[key] = state;
  }
  return targets;
}

function canonical(value) {
  if (Array.isArray(value)) return `[${value.map(canonical).join(',')}]`;
  if (value && typeof value === 'object') {
    const keys = Object.keys(value).sort();
    return `{${keys.map((key) => `${JSON.stringify(key)}:${canonical(value[key])}`).join(',')}}`;
  }
  return JSON.stringify(value);
}

function diff(expected, actual, path, out) {
  const a = typeof expected === 'string' ? expected : canonical(expected);
  const b = typeof actual === 'string' ? actual : canonical(actual);
  if (a === b) return;
  if (expected && actual && typeof expected === 'object' && typeof actual === 'object') {
    const keys = new Set([...Object.keys(expected), ...Object.keys(actual)]);
    for (const key of keys) {
      if (ignore.has(key)) continue;
      diff(expected[key], actual[key], path ? `${path}.${key}` : key, out);
    }
    return;
  }
  out.push(`${path || '<root>'}: ${a} != ${b}`);
}

(async () => {
  const [expectedFile, actualFile] = files;
  const [expected, actual] = await runPair(expectedFile, actualFile);

  const differences = [];
  diff(expected, actual, '', differences);

  if (differences.length === 0) {
    console.log(`OK: ${expectedFile} and ${actualFile} match after ${steps} steps`);
    process.exit(0);
  }

  console.error(`FAIL: ${differences.length} difference(s) after ${steps} steps`);
  for (const line of differences.slice(0, 40)) console.error(`  ${line}`);
  process.exit(1);
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
