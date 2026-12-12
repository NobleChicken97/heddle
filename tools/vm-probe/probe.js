// Loads a Heddle-produced .sb3 into the real Scratch VM, runs it, and asserts something
// observable. This is the verification gate for codegen: a project that loads but does
// not run is worse than one that fails to build.
//
// usage: node probe.js <file.sb3> [--expect-x-increase] [--expect-list name=v1,v2,...]
const fs = require('fs');
const path = require('path');
const VM = require('scratch-vm');
const ScratchStorage = require('scratch-storage').ScratchStorage;

function option(args, flag) {
  const index = args.indexOf(flag);
  return index < 0 ? null : args[index + 1] || '';
}

async function main() {
  const args = process.argv.slice(2);
  const file = args[0] || path.join(__dirname, '..', '..', 'dist', 'hello.sb3');
  const expectX = args.includes('--expect-x-increase');
  const expectedLists = [];
  for (let i = 0; i < args.length; i++) {
    if (args[i] === '--expect-list') expectedLists.push(args[i + 1] || '');
  }
  const expectedSprite = option(args, '--sprite') || 'Cat';
  const expectedVars = [];
  for (let i = 0; i < args.length; i++) {
    if (args[i] === '--expect-var') expectedVars.push(args[i + 1] || '');
  }

  const vm = new VM();
  vm.attachStorage(new ScratchStorage());
  await vm.loadProject(fs.readFileSync(file));

  const names = vm.runtime.targets.map(t =>
    t.isStage ? `${t.getName()} (stage)` : t.getName()
  );
  console.log('targets:', names.join(', '));

  const cat = vm.runtime.targets.find(t => !t.isStage && t.getName() === expectedSprite);
  if (!cat) {
    console.error(`FAIL: no ${expectedSprite} sprite`);
    process.exit(1);
  }

  const before = cat.x;
  vm.start();
  vm.greenFlag();
  for (let i = 0; i < 60; i++) {
    vm.runtime._step();
  }
  const after = cat.x;
  console.log(`cat x: ${before} -> ${after}`);

  // Everything observable, so a failing run is diagnosable from the log alone.
  // Lists live in the same collection as variables, distinguished by type.
  for (const target of vm.runtime.targets) {
    const entries = Object.values(target.variables || {});
    for (const variable of entries) {
      if (variable.type === 'list') {
        console.log(`list ${target.getName()}.${variable.name} = ${JSON.stringify(variable.value)}`);
      } else {
        console.log(`var ${target.getName()}.${variable.name} = ${JSON.stringify(variable.value)}`);
      }
    }
  }

  if (expectX && !(after > before)) {
    console.error('FAIL: sprite did not move');
    process.exit(1);
  }

  for (const spec of expectedVars) {
    const [name, value] = spec.split('=');
    const variable = Object.values(cat.variables || {}).find(
      v => v.type !== 'list' && v.name === name
    );
    if (!variable) {
      console.error(`FAIL: no variable named ${name}`);
      process.exit(1);
    }
    if (String(variable.value) !== value) {
      console.error(`FAIL: ${name} = ${variable.value}, expected ${value}`);
      process.exit(1);
    }
    console.log(`${name} matches ${value}`);
  }

  for (const expectedList of expectedLists) {
    const [name, values] = expectedList.split('=');
    const list = Object.values(cat.variables || {}).find(
      v => v.type === 'list' && v.name === name
    );
    if (!list) {
      console.error(`FAIL: no list named ${name}`);
      process.exit(1);
    }
    const actual = (list.value || []).map(String);
    const wanted = values.split(',');
    if (JSON.stringify(actual) !== JSON.stringify(wanted)) {
      console.error(`FAIL: list ${name} = ${JSON.stringify(actual)}, expected ${JSON.stringify(wanted)}`);
      process.exit(1);
    }
    console.log(`list ${name} matches ${JSON.stringify(wanted)}`);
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
