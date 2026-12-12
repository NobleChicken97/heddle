const fs = require('fs');
const VM = require('scratch-vm');
const ScratchStorage = require('scratch-storage').ScratchStorage;
(async () => {
  const vm = new VM();
  vm.attachStorage(new ScratchStorage());
  await vm.loadProject(fs.readFileSync('../../dist/inventory.sb3'));
  const cat = vm.runtime.targets.find(t => !t.isStage && t.getName() === 'Cat');
  console.log('target keys:', Object.keys(cat).filter(k => /var|list/i.test(k)).join(', '));
  console.log('variables ctor:', cat.variables && cat.variables.constructor && cat.variables.constructor.name);
  console.log('variables keys:', cat.variables && Object.keys(cat.variables).join(', '));
  console.log('raw:', cat.variables && JSON.stringify(cat.variables, (k,v) => k === 'runtime' ? undefined : v).slice(0, 400));
  process.exit(0);
})().catch(e => { console.error(e); process.exit(1); });
