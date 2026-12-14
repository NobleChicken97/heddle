// Runs a Heddle-produced .sb3 in the real Scratch VM and prints one JSON object that
// says how many block operations executed, by opcode, and how long the run took.
//
// This is the measurement behind `heddle bench --vm` and the `heddle-vmt` bench API.
// Keep the shape in sync with `BenchTrace` in crates/heddle-vmt/src/lib.rs.
//
// usage: node bench.js <file.sb3> [steps]
//
//   steps > 0  drive exactly that many runtime steps.
//   steps = 0  drive until every thread has finished (capped), which makes the counts
//              deterministic for a program whose loops terminate.
//
// stdout: {"steps":30,"elapsed_ms":0.8,"executed_blocks":8,
//          "operators":{"operator_add":4,...},"increments":{"Sequencer.stepThread":9}}
// stderr: VM warnings, which are expected (no rendering module) and never fatal.

const fs = require('fs');
const VirtualMachine = require('scratch-vm');
const ScratchStorage = require('scratch-storage').ScratchStorage;

// Like run.js: scratch-vm's minilog backend writes to console.log, which would share
// stdout with the JSON payload. Route every console channel to stderr.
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
// run-to-completion guard: a program that never lets its threads finish must not hang
// the harness forever.
const COMPLETE_STEP_CAP = 2000;

// scratch-vm's own Profiler reads `window.performance`, so it cannot run in Node (setting
// a fake `window` breaks scratch-svg-renderer). The VM only needs `idByName`, `frame`,
// `increment`, `start`, `stop` and `reportFrames`; a counter-only stub is enough and it
// makes the counts cumulative instead of resetting every step.
function makeProfiler() {
  const ids = new Map();
  const names = new Map();
  let nextId = 0;
  const idFor = (name) => {
    if (!ids.has(name)) {
      ids.set(name, nextId);
      names.set(nextId, name);
      nextId += 1;
    }
    return ids.get(name);
  };
  const counters = new Map();
  const increments = new Map();
  return {
    idByName: idFor,
    nameById: (id) => names.get(id),
    frame: (id, arg) => {
      const key = `${id}|${arg}`;
      if (!counters.has(key)) counters.set(key, { id, arg, name: names.get(id), count: 0 });
      return counters.get(key);
    },
    increment: (id) => increments.set(id, (increments.get(id) || 0) + 1),
    start: () => {},
    stop: () => {},
    reportFrames: () => {},
    countersByOpcode: () => {
      const operators = {};
      for (const counter of counters.values()) {
        if (counter.name !== 'blockFunction' || counter.count === 0) continue;
        operators[counter.arg] = (operators[counter.arg] || 0) + counter.count;
      }
      return operators;
    },
    incrementCounts: () => {
      const counts = {};
      for (const [id, count] of increments.entries()) {
        const name = names.get(id);
        if (name && count > 0) counts[name] = count;
      }
      return counts;
    },
  };
}

const file = process.argv[2];
const requested = Number.parseInt(process.argv[3] ?? '', 10);

if (!file) {
  console.error('usage: node bench.js <file.sb3> [steps]');
  process.exit(2);
}

const steps = Number.isFinite(requested) && requested >= 0 ? requested : DEFAULT_STEPS;

async function main() {
  const vm = new VirtualMachine();
  vm.attachStorage(new ScratchStorage());
  await vm.loadProject(fs.readFileSync(file));

  const profiler = makeProfiler();
  vm.runtime.profiler = profiler;

  // `runtime.start()` normally sets `currentStepTime`, which `Sequencer.stepThreads`
  // turns into its per-step work budget. We drive `_step` ourselves and do not want the
  // interval `start()` installs, so set the frame time directly (Scratch runs at 30 FPS).
  vm.runtime.currentStepTime = 1000 / 30;

  const started = process.hrtime.bigint();
  vm.greenFlag();

  let executedSteps = 0;
  if (steps > 0) {
    for (let index = 0; index < steps; index += 1) {
      vm.runtime._step();
      executedSteps += 1;
    }
  } else {
    while (vm.runtime.threads.length > 0 && executedSteps < COMPLETE_STEP_CAP) {
      vm.runtime._step();
      executedSteps += 1;
    }
  }

  const elapsedMs = Number(process.hrtime.bigint() - started) / 1e6;

  const operators = profiler.countersByOpcode();
  const executed = Object.values(operators).reduce((sum, count) => sum + count, 0);

  vm.stopAll();

  const payload = JSON.stringify({
    steps: executedSteps,
    elapsed_ms: Number(elapsedMs.toFixed(3)),
    executed_blocks: executed,
    operators,
    increments: profiler.incrementCounts(),
  });

  // Exit from the write callback: process.exit() can truncate a piped stdout on Windows,
  // and the VM's interval keeps the process alive if we simply return.
  writeStdout(`${payload}\n`, () => process.exit(0));
}

main().catch((error) => {
  writeStderr(error && error.stack ? error.stack : error);
  process.exit(1);
});
