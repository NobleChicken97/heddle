// Runs a Heddle-produced .sb3 in the real Scratch VM and prints the observable state as
// one JSON object on stdout. This is the harness behind `heddle run` and the `heddle-vmt`
// crate; keep the shape in sync with `TargetTrace`/`Trace` in crates/heddle-vmt/src/lib.rs.
//
// usage: node run.js <file.sb3> [steps]
//
// stdout: {"targets": {"Cat": {"variables": {...}, "lists": {...}, "x": 0, "y": 0,
//                       "direction": 90}, "Stage [stage]": {...}}}
// stderr: VM warnings, which are expected (no rendering module) and never fatal.

const fs = require('fs');
const VirtualMachine = require('scratch-vm');
const ScratchStorage = require('scratch-storage').ScratchStorage;

// scratch-vm logs through minilog, whose console backend calls `console.log` at write
// time, so warnings share stdout with the JSON payload. Route every console channel to
// stderr and keep the real stdout for the one trace object.
const writeStdout = process.stdout.write.bind(process.stdout);
const writeStderr = (...args) => {
  process.stderr.write(`${args.map((arg) => String(arg)).join(' ')}\n`);
};
console.log = writeStderr;
console.info = writeStderr;
console.warn = writeStderr;
console.debug = writeStderr;
console.error = writeStderr;

const DEFAULT_STEPS = 60;

const file = process.argv[2];
const requested = Number.parseInt(process.argv[3] ?? '', 10);

if (!file) {
  console.error('usage: node run.js <file.sb3> [steps]');
  process.exit(2);
}

const steps = Number.isFinite(requested) && requested >= 0 ? requested : DEFAULT_STEPS;

// JSON has no NaN or Infinity, and a project can set either. Coerce to a number the Rust
// side can parse instead of emitting null and failing deserialization.
function finite(value) {
  return typeof value === 'number' && Number.isFinite(value) ? value : 0;
}

async function main() {
  const vm = new VirtualMachine();
  vm.attachStorage(new ScratchStorage());
  await vm.loadProject(fs.readFileSync(file));

  vm.start();
  vm.greenFlag();
  for (let index = 0; index < steps; index += 1) {
    vm.runtime._step();
  }

  const targets = {};
  for (const target of vm.runtime.targets) {
    if (!target) continue;
    const key = `${target.getName()}${target.isStage ? ' [stage]' : ''}`;
    const state = {
      variables: {},
      lists: {},
      x: finite(target.x),
      y: finite(target.y),
      direction: finite(target.direction),
    };

    // Lists live in the same collection as variables, distinguished by type. Library
    // temporaries (`__heddle_*`) are not program state; diff.js makes the same exclusion.
    for (const variable of Object.values(target.variables ?? {})) {
      if (variable.name.startsWith('__heddle_')) continue;
      if (variable.type === 'list') {
        state.lists[variable.name] = (variable.value ?? []).map(String);
      } else {
        state.variables[variable.name] = String(variable.value);
      }
    }

    targets[key] = state;
  }

  vm.stopAll();

  // Exit from the write callback: process.exit() can truncate a piped stdout on Windows,
  // and the VM's interval keeps the process alive if we simply return.
  const payload = `${JSON.stringify({ targets })}\n`;
  writeStdout(payload, () => process.exit(0));
}

main().catch((error) => {
  writeStderr(error && error.stack ? error.stack : error);
  process.exit(1);
});
