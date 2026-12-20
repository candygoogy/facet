// Produce the static site without network access. The workflow supplies a
// published release. A local checkout can be built from the README alone.
const {cpSync, readFileSync, writeFileSync} = require('node:fs');
const {join} = require('node:path');
const read = file => readFileSync(join(__dirname, file), 'utf8');

function releaseData(readme, published) {
  let release, sizeLabel = '';
  if (published) {
    const tag = published.tag_name;
    if (published.draft !== false || published.prerelease !== false || !/^v\d+\.\d+\.\d+$/.test(tag))
      throw Error('Expected a published stable Facet release');
    release = tag.slice(1);
    const installer = published.assets.find(a => a.name === 'facet-setup-' + release + '.exe');
    if (installer?.state !== 'uploaded' || !Number.isSafeInteger(installer.size) || installer.size <= 0)
      throw Error('Missing or incomplete installer for ' + tag);
    sizeLabel = ' · ' + (installer.size / 1048576).toFixed(2) + ' MiB';
  } else {
    release = readme.match(/^\*\*Status:\*\* version (\d+\.\d+\.\d+)\b/m)?.[1];
    if (!release) throw Error('Cannot find the release in the README status');
  }
  const base = 'https://github.com/candygoogy/facet/releases/download/v';
  return {release, sizeLabel, installer:base + release + '/facet-setup-' + release + '.exe'};
}

// Only use the direct comparison with Snipping Tool, never a comparison
// between two Facet versions elsewhere in the README.
function benchmarkData(readme) {
  const match = readme.match(/^\| Metric \(4K, 240 Hz, idle PC\) \| \*\*Facet (\d+\.\d+\.\d+)\*\* \| Snipping Tool (\d+(?:\.\d+){3}) \|\r?\n((?:\|[^\n]*\n)+)/m);
  if (!match) throw Error('Check the README benchmark table and display setup');
  const [, tested, snipping, table] = match;
  const rows = table.replaceAll('*', '').split('\n').map(line => line.split('|').map(cell => cell.trim()));
  const get = label => {
    const matches = rows.filter(row => row[1]?.startsWith(label));
    if (matches.length !== 1) throw Error('Expected one benchmark row for ' + label);
    return matches[0];
  };
  const warm = get('Win+Shift+S → capture screen visible (warm,');
  const idle = get('Win+Shift+S → capture screen visible (after 15 s idle,');
  const copy = get('Confirm selection → image on clipboard (warm / after 15 s idle)');
  function cell(text, pattern) {
    const pair = text?.match(pattern)?.slice(1).map(Number);
    if (!pair || !pair.every(n => Number.isFinite(n) && n > 0)) throw Error('Invalid timings in ' + text);
    return pair;
  }
  const capturePattern = /^(\d+(?:\.\d+)?) ms \(p95 (\d+(?:\.\d+)?) ms\)$/;
  const copyPattern = /^(\d+(?:\.\d+)?) ms \/ (\d+(?:\.\d+)?) ms \(p95 \d+(?:\.\d+)? \/ \d+(?:\.\d+)? ms\)$/;
  const [warmFacet,p95Facet] = cell(warm[2],capturePattern);
  const [warmSnip,p95Snip] = cell(warm[3],capturePattern);
  const [idleFacet,p95IdleFacet] = cell(idle[2],capturePattern);
  const [idleSnip,p95IdleSnip] = cell(idle[3],capturePattern);
  const [copyFacet,copyIdleFacet] = cell(copy[2],copyPattern);
  const [copySnip,copyIdleSnip] = cell(copy[3],copyPattern);
  const setup = readme.match(/same idle PC \(([\w .+-]+), ([\w .+-]+), one 4K monitor at 240 Hz, Windows 11 build (\d+)\)/);
  const snipRuns = readme.match(/Snipping Tool: (\d+) warm and (\d+) idle runs; 0 missed/);
  const warmRuns = warm[1].match(/(\d+) presses\)/)?.[1];
  const idleRuns = idle[1].match(/(\d+) presses\)/)?.[1];
  if (!setup || !snipRuns || !warmRuns || !idleRuns) throw Error('Review the benchmark method and sample counts');
  const [,cpu,gpu,windowsBuild] = setup;
  const [,snipWarmRuns,snipIdleRuns] = snipRuns;

  function metric(caption, values, increment) {
    const limit = Math.ceil(Math.max(...values.flat()) / increment) * increment;
    return {caption, values, limit};
  }
  const timings = [
    metric('Shortcut to first dimmed frame', [[warmFacet,idleFacet],[warmSnip,idleSnip]], 20),
    metric('Selection confirmed to image on clipboard', [[copyFacet,copyIdleFacet],[copySnip,copyIdleSnip]], 5)
  ];
  return {
    tested, snipping, cpu, gpu, windowsBuild, warmRuns, idleRuns, snipWarmRuns, snipIdleRuns,
    warmFacet, warmSnip, idleFacet, idleSnip, p95Facet, p95Snip, p95IdleFacet, p95IdleSnip,
    copyFacet, copySnip, copyIdleFacet, copyIdleSnip, timings:JSON.stringify(timings)
  };
}

function render(readme, published) {
  const data = {...releaseData(readme, published), ...benchmarkData(readme)};
  data.comparisonNote = data.tested === data.release ? '' : ' The current download is Facet ' + data.release + '.';
  const pages = {};
  for (const name of ['index.html','how-we-tested.html']) {
    pages[name] = read('src/' + name).replace(/\{\{(\w+)\}\}/g, (_, key) => {
      if (!Object.hasOwn(data, key)) throw Error('Missing template value ' + key);
      return data[key];
    });
  }
  return pages;
}

if (require.main === module) {
  const file = process.env.FACET_RELEASE_FILE;
  const pages = render(read('../README.md'), file ? JSON.parse(readFileSync(file, 'utf8')) : undefined);
  const dist = join(__dirname, 'dist');
  cpSync(join(__dirname, 'public'), dist, {recursive:true});
  for (const [file, html] of Object.entries(pages)) writeFileSync(join(dist, file), html);
}
module.exports = {render, releaseData, benchmarkData};
