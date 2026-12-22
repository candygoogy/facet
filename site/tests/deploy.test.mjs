import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {readFileSync} from 'node:fs';
import {test} from 'node:test';
import {prepare, publish} from '../deploy.mjs';
import worker from '../video.mjs';

const release = process.env.FACET_RELEASE_FILE;
const site = prepare(release && JSON.parse(readFileSync(release, 'utf8')));
const production = {
  GITHUB_EVENT_NAME:'push', GITHUB_REF:'refs/heads/main', GITHUB_SHA:'a'.repeat(40),
  GITHUB_REPOSITORY:'candygoogy/facet', CLOUDFLARE_ACCOUNT_ID:'b'.repeat(32), CLOUDFLARE_API_TOKEN:'test-only'
};
const response = result => Response.json({success:true, result});

test('rejects a superseded installer and limits Worker invocations to the demos', () => {
  assert.throws(() => prepare({
    tag_name:'v99.8.7', draft:false, prerelease:false,
    assets:[{name:'facet-setup-99.8.7.exe', state:'uploaded', size:123456}]
  }), /Stale release/);
  assert.deepEqual(site.config.run_worker_first, Object.keys(site.manifest).filter(key => /\.(mp4|webm)$/.test(key)));
  assert.match(site.config._headers, /script-src 'self' 'sha256-[A-Za-z0-9+/]{43}='/);
});

test('fingerprinted files are cached for a year while pages and media revalidate', () => {
  const fingerprinted = Object.keys(site.manifest).filter(path => path.startsWith('/assets/'));
  assert.ok(fingerprinted.length >= 6);
  const pages = ['/index.html','/how-we-tested.html'].map(page => readFileSync(new URL('../dist' + page, import.meta.url), 'utf8'));
  for (const path of fingerprinted) {
    const bytes = readFileSync(new URL('../dist' + path, import.meta.url));
    // A changed file must get a new name, or a returning visitor keeps the old copy for a year.
    assert.equal(path.split('.').at(-2), createHash('sha256').update(bytes).digest('hex').slice(0, 10), path);
  }
  // Pages refer to scripts and styles only by fingerprinted names.
  for (const html of pages) {
    for (const [, ref] of html.matchAll(/(?:src|href)="([^"#:]+\.(?:js|css|woff2))"/g)) assert.match(ref, /^assets\//);
  }
  const rules = site.config._headers.split(/\n(?=\/)/);
  assert.ok(rules.includes('/assets/*\n  Cache-Control: public, max-age=31536000, immutable'));
  assert.equal(rules.filter(rule => /Cache-Control/.test(rule)).length, 2);
  assert.ok(rules.some(rule => rule.startsWith('/media/*\n  Cache-Control: public, max-age=3600, must-revalidate')));
});

test('no upload from forks, tags, pull requests or missing credentials', async () => {
  for (const change of [{GITHUB_REPOSITORY:'fork/facet'}, {GITHUB_REF:'refs/tags/v1.0.0'},
    {GITHUB_EVENT_NAME:'pull_request'}, {CLOUDFLARE_API_TOKEN:''}, {CLOUDFLARE_ACCOUNT_ID:''}]) {
    await assert.rejects(publish(site, {...production, ...change}, () => assert.fail('Unexpected request')),
      /Invalid production environment/);
  }
});

test('upload only requested assets, then bind the completed upload to the existing Worker', async () => {
  const hash = site.manifest['/index.html'].hash;
  for (const cached of [false, true]) {
    const calls = [];
    await publish(site, production, async (url, {method, body, headers, redirect}) => {
      const path = new URL(url).pathname.split('/workers/')[1];
      assert.equal(redirect, 'error');
      calls.push(method + ' ' + path);
      if (path === 'assets/upload') {
        assert.equal(headers.Authorization, 'Bearer session');
        assert.deepEqual([...body.keys()], [hash]);
        assert.equal(await body.get(hash).text(), site.files.get(hash).data);
        return response({jwt:'complete'});
      }
      assert.equal(headers.Authorization, 'Bearer test-only');
      if (path.endsWith('/assets-upload-session')) {
        assert.deepEqual(JSON.parse(body).manifest, site.manifest);
        return response(cached ? {jwt:'complete', buckets:[]} : {jwt:'session', buckets:[[hash]]});
      }
      const metadata = JSON.parse(body.get('metadata'));
      assert.deepEqual(metadata.assets, {jwt:'complete', config:site.config});
      assert.equal(await body.get(metadata.main_module).text(), readFileSync(new URL('../video.mjs', import.meta.url), 'utf8'));
      return response({});
    });
    assert.deepEqual(calls, ['POST scripts/facet-site/assets-upload-session',
      ...cached ? [] : ['POST assets/upload'], 'PUT scripts/facet-site']);
  }
});

test('a failed or incomplete upload never changes the live Worker', async () => {
  for (const fail of [response({}), new Response('private response', {status:403})]) {
    await assert.rejects(publish(site, production, async (url, {method}) => {
      assert.equal(method, 'POST');
      if (url.endsWith('assets-upload-session'))
        return response({jwt:'session', buckets:[[site.manifest['/index.html'].hash]]});
      return fail;
    }), /^Error: (Incomplete asset upload|Cloudflare .* returned HTTP 403)$/);
  }
});

test('video seeking returns the requested bytes, including Safari probes and suffix ranges', async () => {
  const bytes = Uint8Array.from({length:127}, (_, i) => i);
  const get = (range, headers = {}, method = 'GET') => worker.fetch(
    new Request('https://facet.candygoogy.dev/media/zones.mp4', {method, headers:{Range:range, ...headers}}),
    {ASSETS:{fetch:async () => new Response(bytes, {headers:{ETag:'"original"'}})}}
  );
  for (let start = 0; start < bytes.length; start += 7) {
    for (const length of [2, 13, 128]) {
      const end = Math.min(start + length, bytes.length) - 1;
      const result = await get('bytes=' + start + '-' + (start + length - 1));
      assert.equal(result.status, 206);
      assert.equal(result.headers.get('Content-Range'), 'bytes ' + start + '-' + end + '/' + bytes.length);
      assert.deepEqual(await result.bytes(), bytes.slice(start, end + 1));
    }
  }
  assert.deepEqual(await (await get('bytes=-5')).bytes(), bytes.slice(-5));
  assert.deepEqual(await (await get('bytes=4-')).bytes(), bytes.slice(4));
  for (const range of ['bytes=-0','bytes=127-']) assert.equal((await get(range)).status, 416);
  for (const range of ['bytes=9-2','bytes=0-1,4-5','invalid']) assert.equal((await get(range)).status, 200);
  assert.equal((await get('bytes=0-1', {'If-Range':'"changed"'})).status, 200);
  assert.equal((await get('bytes=0-1', {}, 'HEAD')).body, null);
});
