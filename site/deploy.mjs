// Upload a tested artifact to the existing Worker. No DNS, route or account permissions.
import {createHash} from 'node:crypto';
import {readFileSync, readdirSync} from 'node:fs';
import {extname, join} from 'node:path';
import {site as build} from './build.cjs';

const root = import.meta.dirname;
const types = {
  '.mp4':'video/mp4', '.webm':'video/webm', '.woff2':'font/woff2', '.txt':'text/plain; charset=utf-8',
  '.html':'text/html; charset=utf-8', '.css':'text/css; charset=utf-8', '.js':'application/javascript; charset=utf-8',
  '.xml':'application/xml; charset=utf-8', '.jpg':'image/jpeg', '.webp':'image/webp', '.png':'image/png', '.ico':'image/x-icon'
};

function assetPaths(dir) {
  return readdirSync(dir, {recursive:true, withFileTypes:true}).filter(entry => {
    if (entry.isSymbolicLink()) throw Error('Unexpected link in ' + dir);
    return entry.isFile();
  }).map(entry => join(entry.parentPath, entry.name).slice(dir.length).replaceAll('\\','/')).sort();
}

export function prepare(release, dist = join(root, 'dist')) {
  const built = build(readFileSync(join(root, '../README.md'), 'utf8'), release);
  const expected = [...built.keys()].map(path => '/' + path).sort();
  if (assetPaths(dist).join('\n') !== expected.join('\n')) throw Error('Unexpected or missing site files');
  const manifest = {}, files = new Map(), videos = [], hashes = new Set(), styles = new Set();
  for (const path of expected) {
    const ext = extname(path);
    const type = types[ext];
    if (!type || !/^\/(?:(?:media\/)?[\w-]+|assets\/[\w-]+\.[0-9a-f]{10})\.\w+$/.test(path)) throw Error('Unsupported asset ' + path);
    const bytes = readFileSync(join(dist, path));
    const source = built.get(path.slice(1));
    if (!bytes.equals(source)) throw Error('Stale release or changed artifact at ' + path);

    const data = bytes.toString('base64');
    const hash = createHash('sha256').update(data + ext.slice(1)).digest('hex').slice(0,32);
    manifest[path] = {hash, size:bytes.length};
    files.set(hash, {type, data});
    if (type.startsWith('video/')) videos.push(path);
    if (ext === '.html') {
      // The inline theme initializer must run before first paint. Hash its actual text.
      const html = source.toString('utf8');
      const digest = text => "'sha256-" + createHash('sha256').update(text.replaceAll('\r\n','\n')).digest('base64') + "'";
      for (const [,script] of html.matchAll(/<script>([\s\S]*?)<\/script>/g)) hashes.add(digest(script));
      // Both pages carry the same inlined stylesheet.
      for (const [,style] of html.matchAll(/<style>([\s\S]*?)<\/style>/g)) styles.add(digest(style));
    }
  }
  if (hashes.size !== 1 || styles.size !== 1 || !videos.length) throw Error('Review theme, style or video routing changes');
  const config = {
    html_handling:'auto-trailing-slash', not_found_handling:'none', run_worker_first:videos,
    _headers:[
      '/*',
      "  Content-Security-Policy: default-src 'self'; script-src 'self' " + [...hashes][0] + "; style-src 'self' " + [...styles][0] + "; img-src 'self' data:; media-src 'self'; font-src 'self'; connect-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'self'; form-action 'none'; upgrade-insecure-requests",
      '  Strict-Transport-Security: max-age=31536000',
      '  Referrer-Policy: strict-origin-when-cross-origin',
      '  X-Content-Type-Options: nosniff',
      '  X-Frame-Options: DENY',
      '  Permissions-Policy: camera=(), microphone=(), geolocation=()',
      // Fingerprinted names change with their content.
      '/assets/*',
      '  Cache-Control: public, max-age=31536000, immutable',
      '/media/*',
      '  Cache-Control: public, max-age=3600, must-revalidate',''
    ].join('\n')
  };
  return {manifest, files, config};
}

export async function publish({manifest, files, config}, env, request = fetch) {
  const {CLOUDFLARE_ACCOUNT_ID:id, CLOUDFLARE_API_TOKEN:token, GITHUB_SHA:sha} = env;
  if (!id || !/^[a-f0-9]{32}$/.test(id) || !token || !/^[a-f0-9]{40}$/.test(sha) ||
      env.GITHUB_REPOSITORY !== 'candygoogy/facet' || env.GITHUB_REF !== 'refs/heads/main' ||
      !['push','workflow_dispatch'].includes(env.GITHUB_EVENT_NAME)) throw Error('Invalid production environment');
  const endpoint = '/scripts/facet-site';
  async function api(path, method, body, bearer) {
    const headers = {Authorization:'Bearer ' + bearer};
    if (typeof body === 'string') headers['Content-Type'] = 'application/json';
    const response = await request('https://api.cloudflare.com/client/v4/accounts/' + id + '/workers' + path,
      {method, headers, body, redirect:'error', signal:AbortSignal.timeout(90000)});
    // Never log a response body. Upload responses contain short-lived credentials.
    if (!response.ok) throw Error('Cloudflare ' + path + ' returned HTTP ' + response.status);
    const data = await response.json();
    if (!data.success) throw Error('Cloudflare rejected ' + path);
    return data.result;
  }

  const session = await api(endpoint + '/assets-upload-session', 'POST', JSON.stringify({manifest}), token);
  if (!session.jwt) throw Error('Missing asset session');
  let jwt = session.buckets.length ? null : session.jwt;
  for (const bucket of session.buckets) {
    const form = new FormData();
    for (const hash of bucket) {
      const {data, type} = files.get(hash);
      form.append(hash, new Blob([data], {type}), hash);
    }
    const result = await api('/assets/upload?base64=true', 'POST', form, session.jwt);
    if (result?.jwt) jwt = result.jwt;
  }
  if (!jwt) throw Error('Incomplete asset upload');

  const metadata = {
    main_module:'video.mjs', compatibility_date:'2026-12-20',
    bindings:[{type:'assets', name:'ASSETS'}], assets:{jwt, config},
    observability:{enabled:true, head_sampling_rate:0.01, traces:{enabled:true, head_sampling_rate:0.01}},
    annotations:{'workers/message':'Facet website ' + sha}
  };
  const upload = new FormData();
  upload.append('metadata', JSON.stringify(metadata));
  upload.append('video.mjs', new Blob([readFileSync(join(root, 'video.mjs'))],
    {type:'application/javascript+module'}), 'video.mjs');
  await api(endpoint, 'PUT', upload, token);
}

if (import.meta.main) {
  const path = process.env.FACET_RELEASE_FILE;
  const site = prepare(path ? JSON.parse(readFileSync(path, 'utf8')) : undefined);
  console.log('Verified', Object.keys(site.manifest).length, 'assets and', site.config.run_worker_first.length, 'video routes');
  if (process.argv[2] === '--publish') {
    if (!path) throw Error('A published installer is required');
    await publish(site, process.env);
  }
}
