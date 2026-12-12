// Loads a Heddle-produced .sb3 into the real Scratch VM, runs it, and asserts it does
// something observable. This is the verification gate for codegen: a project that loads
// but does not run is worse than one that fails to build.
const fs = require('fs');
const path = require('path');
const VM = require('scratch-vm');
const ScratchStorage = require('scratch-storage').ScratchStorage;

async function main() {
  const file = process.argv[2] || path.join(__dirname, '..', '..', 'dist', 'hello.sb3');
  const vm = new VM();
  vm.attachStorage(new ScratchStorage());

  await vm.loadProject(fs.readFileSync(file));

  const names = vm.runtime.targets.map(t => (t.isStage ? `${t.getName()} (stage)` : t.getName()));
  console.log('targets:', names.join(', '));

  vm.start();
  vm.greenFlag();

  const cat = vm.runtime.targets.find(t => !t.isStage && t.getName() === 'Cat');
  if (!cat) {
    console.error('FAIL: no Cat sprite');
    process.exit(1);
  }

  const before = cat.x;
  for (let i = 0; i < 60; i++) {
    vm.runtime._step();
  }
  const after = cat.x;

  console.log(`cat x: ${before} -> ${after}`);
  if (!(after > before)) {
    console.error('FAIL: sprite did not move');
    process.exit(1);
  }

  const opcodes = [...new Set(Object.values(cat.blocks._blocks).map(b => b.opcode))].sort();
  console.log('opcodes:', opcodes.join(', '));

  vm.stopAll();
  console.log('OK');
  process.exit(0);
}

main().catch(error => {
  console.error('VM error:', error);
  process.exit(1);
});
