// Times pairs of projects in one Node process, many rounds, and prints the median
// difference of each pair. This is what `heddle bench --calibrate` uses.
//
// Starting Node and loading the VM costs hundreds of milliseconds, and the JIT warms as a
// process runs. Timing each project in its own process therefore mixes the block's cost with
// process-level noise that is larger than the block. Running the pairs in the same process,
// baseline and test adjacent, keeps the machine state comparable and lets the median
// converge.
//
// usage: node calibrate.js <spec.json> [rounds]
//
//   spec.json: {"pairs": [{"base": "/abs/a.sb3", "test": "/abs/b.sb3"}, ...]}
//   rounds:    how many times each pair runs (default 3); each run builds a fresh VM
//
// stdout: {"rounds":N,"runs":[{"base":{...trace},"test":{...trace},"delta_ms":12.3}, ...]} —
//         one entry per pair, in spec order. delta_ms is the median of (test - base) over the
//         rounds, and the traces are the ones from that median round.
// stderr: VM warnings, which are expected (no rendering module) and never fatal.

const fs = require('fs');
const VirtualMachine = require('scratch-vm');
const ScratchStorage = require('scratch-storage').ScratchStorage;

// Same reason as bench.js: scratch-vm's minilog writes to console.log, which shares stdout
// with the JSON payload.
const writeStdout = process.stdout.write.bind(process.stdout);
const writeStderr = (...args) => {
  process.stderr.write(`${args.map((arg) => String(arg)).join(' ')}\n`);
};
console.log = writeStderr;
console.info = writeStderr;
console.warn = writeStderr;
console.debug = writeStderr;
console.error = writeStderr;

// run-to-completion guard, as in bench.js.
const COMPLETE_STEP_CAP = 2000;

// The same counter-only profiler as bench.js: scratch-vm's own needs `window.performance`.
// One instance serves the whole process. scratch-vm caches the profiler frame ids in module
// scope, so a second profiler instance would receive ids minted by the first and count
// nothing; instead every run takes a snapshot and subtracts it from the next.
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
  const operatorsFrom = (totals) => {
    const operators = {};
    for (const counter of counters.values()) {
      if (counter.name !== 'blockFunction') continue;
      const count = counter.count - (totals.get(`${counter.id}|${counter.arg}`) || 0);
      if (count > 0) operators[counter.arg] = (operators[counter.arg] || 0) + count;
    }
    return operators;
  };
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
    snapshot: () => ({
      counters: new Map(Array.from(counters, ([key, counter]) => [key, counter.count])),
      increments: new Map(increments),
    }),
    operatorsSince: (snapshot) => operatorsFrom(snapshot.counters),
    incrementsSince: (snapshot) => {
      const counts = {};
      for (const [id, count] of increments.entries()) {
        const name = names.get(id);
        const delta = count - (snapshot.increments.get(id) || 0);
        if (name && delta > 0) counts[name] = delta;
      }
      return counts;
    },
  };
}

const specPath = process.argv[2];
const requested = Number.parseInt(process.argv[3] ?? '', 10);
const rounds = Number.isFinite(requested) && requested > 0 ? requested : 3;

if (!specPath) {
  writeStderr('usage: node calibrate.js <spec.json> [rounds]');
  process.exit(2);
}
// One VM and one profiler for the whole process. Loading a project replaces the targets and
// threads, and scratch-vm caches profiler frame ids in module scope, so a fresh profiler per
// run would count nothing.
const vm = new VirtualMachine();
vm.attachStorage(new ScratchStorage());
vm.runtime.currentStepTime = 1000 / 30;
const profiler = makeProfiler();
vm.runtime.profiler = profiler;

async function runOnce(bytes) {
  await vm.loadProject(bytes);
  const snapshot = profiler.snapshot();

  const started = process.hrtime.bigint();
  vm.greenFlag();
  let steps = 0;
  while (vm.runtime.threads.length > 0 && steps < COMPLETE_STEP_CAP) {
    vm.runtime._step();
    steps += 1;
  }
  const elapsedMs = Number(process.hrtime.bigint() - started) / 1e6;

  const operators = profiler.operatorsSince(snapshot);
  const increments = profiler.incrementsSince(snapshot);
  const executed = Object.values(operators).reduce((sum, count) => sum + count, 0);
  vm.stopAll();

  return {
    steps,
    elapsed_ms: Number(elapsedMs.toFixed(3)),
    executed_blocks: executed,
    operators,
    increments,
  };
}

async function main() {
  const spec = JSON.parse(fs.readFileSync(specPath, 'utf8'));
  const pairs = spec.pairs.map((pair) => ({
    base: fs.readFileSync(pair.base),
    test: fs.readFileSync(pair.test),
  }));
  const samples = pairs.map(() => []);

  for (let round = 0; round < rounds; round += 1) {
    // Alternating direction cancels a drift that would otherwise favour whichever half of
    // the pair runs later.
    const order = pairs.map((_, index) => index);
    if (round % 2 === 1) order.reverse();

    for (const index of order) {
      // The baseline is measured immediately before its test, in the same round, so the
      // machine state the two runs see is as equal as this harness can make it, and an
      // error in one pair cannot shift every other pair's number.
      const base = await runOnce(pairs[index].base);
      const test = await runOnce(pairs[index].test);
      samples[index].push({ delta: test.elapsed_ms - base.elapsed_ms, base, test });
    }
  }

  // The median of the differences, not the minimum: noise on a difference is symmetric, so
  // the minimum would report whichever round the noise flattered and bias every weight
  // downwards. The traces come from the round whose difference is the median, and the counts
  // are identical across rounds because the programs are deterministic.
  const runs = samples.map((list) => {
    const sorted = [...list].sort((left, right) => left.delta - right.delta);
    const chosen = sorted[Math.floor(sorted.length / 2)];
    return {
      base: chosen.base,
      test: chosen.test,
      delta_ms: Number(chosen.delta.toFixed(3)),
    };
  });

  writeStdout(`${JSON.stringify({ rounds, runs })}\n`, () => process.exit(0));
}

main().catch((error) => {
  writeStderr(error && error.stack ? error.stack : error);
  process.exit(1);
});
