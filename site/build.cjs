// Produce the static site without network access. The workflow supplies a
// published release. A local checkout can be built from the README alone.
const {createHash} = require('node:crypto');
const {mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync} = require('node:fs');
const {dirname, join} = require('node:path');
const read = file => readFileSync(join(__dirname, file), 'utf8');

// These files get a name made from their content, so they can be cached for a year.
// common.js and motion.js come after the scripts they load. Scripts refer to
// everything else in media/ by its plain name, which stays revalidated.
const fingerprinted = ['media/three.js', 'media/hardware.js', 'selection.js', 'common.js', 'site.js', 'motion.js',
  'media/manrope.woff2', 'media/facet.png', 'media/facet.ico'];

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
  const setup = readme.match(/same idle PC \(([\w .+-]+), ([\w .+-]+), 4K at 240 Hz, Windows 11 build (\d+)\)/);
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

function fingerprint(path, bytes) {
  const name = path.split('/').pop();
  const dot = name.lastIndexOf('.');
  const hash = createHash('sha256').update(bytes).digest('hex').slice(0, 10);
  return 'assets/' + name.slice(0, dot) + '.' + hash + name.slice(dot);
}

// Replace every quoted or url() reference to a file and count the replacements.
function relink(text, from, to, used) {
  const pattern = new RegExp('(["\'(])' + from.replace(/[.]/g, '\\.') + '(?=["\')])', 'g');
  return text.replace(pattern, (_, quote) => {
    used.add(from);
    return quote + to;
  });
}

function render(readme, published) {
  const data = {...releaseData(readme, published), ...benchmarkData(readme)};
  data.comparisonNote = data.tested === data.release ? '' : ' The current download is Facet ' + data.release + '.';
  const pages = {};
  const index = read('src/index.html');
  data.themeScript = index.match(/<script>.*?<\/script>/s)[0];
  data.header = index.match(/<header>.*?<\/header>/s)[0].replace(/(<a\b[^>]*\bhref=")#([^"]+)"/g,
    (_, anchor, section) => anchor + 'index.html' + (section === 'top' ? '' : '#' + section) + '"');
  for (const name of ['index.html','how-we-tested.html']) {
    const source = name === 'index.html' ? index : read('src/' + name);
    pages[name] = source.replace(/\{\{(\w+)\}\}/g, (_, key) => {
      if (!Object.hasOwn(data, key)) throw Error('Missing template value ' + key);
      return data[key];
    });
  }
  return pages;
}

// Every file of the built site, by served path. deploy.mjs checks the artifact against this.
function site(readme, published) {
  const pub = join(__dirname, 'public');
  const files = new Map();
  for (const entry of readdirSync(pub, {recursive:true, withFileTypes:true})) {
    if (!entry.isFile()) continue;
    const path = join(entry.parentPath, entry.name).slice(pub.length + 1).replaceAll('\\', '/');
    files.set(path, readFileSync(join(pub, path)));
  }
  const renamed = new Map();
  const used = new Set();
  for (const path of fingerprinted) {
    let bytes = files.get(path);
    if (!bytes) throw Error('Missing ' + path);
    if (path === 'motion.js' || path === 'common.js') {
      let text = bytes.toString('utf8');
      for (const [from, to] of renamed) text = relink(text, from, to, used);
      bytes = Buffer.from(text);
    }
    files.delete(path);
    renamed.set(path, fingerprint(path, bytes));
    files.set(renamed.get(path), bytes);
  }
  // The stylesheet goes into each page, one request fewer before the first paint.
  // The content security policy allows the block by its hash.
  const font = 'media/manrope.woff2';
  const styles = ['style.css', 'selection.css'];
  const css = styles.map(path => relink(files.get(path).toString('utf8'), font, renamed.get(font), used)
    .replaceAll('\r\n', '\n').trimEnd()).join('\n');
  for (const path of styles) files.delete(path);
  const link = '<link rel="stylesheet" href="style.css">';
  for (let [name, html] of Object.entries(render(readme, published))) {
    if (html.split(link).length !== 2) throw Error('Expected one stylesheet link in ' + name);
    html = html.replace(link, () => '<style>' + css + '</style>');
    for (const [from, to] of renamed) html = relink(html, from, to, used);
    files.set(name, Buffer.from(html));
  }
  for (const path of renamed.keys()) if (!used.has(path)) throw Error('Nothing refers to ' + path);
  return files;
}

if (require.main === module) {
  const file = process.env.FACET_RELEASE_FILE;
  const files = site(read('../README.md'), file ? JSON.parse(readFileSync(file, 'utf8')) : undefined);
  const dist = join(__dirname, 'dist');
  rmSync(dist, {recursive:true, force:true});
  for (const [path, bytes] of files) {
    mkdirSync(dirname(join(dist, path)), {recursive:true});
    writeFileSync(join(dist, path), bytes);
  }
}
module.exports = {render, site, releaseData, benchmarkData};
