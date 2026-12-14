// Checks that every block a build's source map names is a block the project actually has.
//
// The map is a side table on the IR: codegen fills it, a pass may add to it, and the build
// prunes it to the graph it emits. A stale entry would point a diagnostic at a block that no
// longer exists, so this reads the project the way a player would — the VM's own loaded
// graph is the oracle — and fails if the map names anything else.
//
// usage: node check-map.js <file.sb3> [file.sb3.map.json]
const fs = require('fs');
const path = require('path');
const VM = require('scratch-vm');
const ScratchStorage = require('scratch-storage').ScratchStorage;

async function main() {
  const args = process.argv.slice(2);
  const file = args[0] || path.join(__dirname, '..', '..', 'dist', 'hello.sb3');
  const mapFile = args[1] || `${file}.map.json`;
  if (!fs.existsSync(mapFile)) {
    console.error(`FAIL: no source map at ${mapFile}`);
    process.exit(1);
  }
  const map = JSON.parse(fs.readFileSync(mapFile, 'utf8'));

  const vm = new VM();
  vm.attachStorage(new ScratchStorage());
  await vm.loadProject(fs.readFileSync(file));

  const ids = new Set();
  for (const target of vm.runtime.targets) {
    for (const id of Object.keys(target.blocks._blocks)) ids.add(id);
  }

  const entries = Object.keys(map.blocks || {});
  const missing = entries.filter(id => !ids.has(id));
  if (missing.length > 0) {
    const shown = missing.slice(0, 5).join(', ');
    console.error(
      `FAIL: ${missing.length} source map ${missing.length === 1 ? 'entry names' : 'entries name'} ` +
        `a block the project does not have: ${shown}`
    );
    process.exit(1);
  }

  console.log(`source map ok: ${entries.length} entries, every block the project has`);
  // The VM keeps an interval alive; node would otherwise never exit.
  process.exit(0);
}

main().catch(error => {
  console.error(`FAIL: ${error && error.message ? error.message : error}`);
  process.exit(1);
});
