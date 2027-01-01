const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');
const { readFileSync, readdirSync, statSync } = require('node:fs');
const { brotliDecompressSync } = require('node:zlib');
const { join } = require('node:path');
const { after, describe } = require('node:test');
const { pathToFileURL } = require('node:url');
const { chromium, firefox, webkit } = require('playwright');

const {render, releaseData, benchmarkData} = require('../build.cjs');
const {registerTests, wantBrowser, wantUnit} = require('./part.cjs');
// A frozen page never answers page.evaluate, so every test has a limit of its own.
const test = registerTests({timeout:90000});

function withTimeout(promise, ms, label) {
  let timer;
  return Promise.race([
    promise,
    new Promise((_, reject) => {
      timer = setTimeout(() => reject(new Error(label + ' timed out after ' + ms + 'ms')), ms);
      timer.unref();
    })
  ]).finally(() => clearTimeout(timer));
}

async function closeBrowser(browser, ms = 15000) {
  await withTimeout(browser.close(), ms, 'browser.close');
}

// Check WebGL2 support and release the throwaway probe context immediately so
// probes do not hold extra contexts inside a pooled browser process.
const hasWebGL2 = page => page.evaluate(() => {
  const gl = document.createElement('canvas').getContext('webgl2');
  if (!gl) return false;
  gl.getExtension('WEBGL_lose_context')?.loseContext();
  return true;
});

// Track named steps with a host-side timeout and browser diagnostics so a
// wedged renderer or untimed Playwright call fails quickly with the active
// step and console output instead of hanging silently until the 90s ceiling.
function trackSteps(page) {
  const log = [], pageErrors = [], failedRequests = [], completed = [];
  let crashed = false, closed = false;
  page.on('console', message => {
    log.push(message.type() + ': ' + message.text());
    if (log.length > 20) log.shift();
  });
  page.on('pageerror', err => pageErrors.push(err.message));
  page.on('crash', () => { crashed = true; });
  page.on('close', () => { closed = true; });
  page.on('requestfailed', req => {
    failedRequests.push(req.url() + ' (' + (req.failure()?.errorText || 'failed') + ')');
  });

  async function probe() {
    if (closed || crashed) return { skipped: closed ? 'closed' : 'crashed' };
    try {
      return await withTimeout(page.evaluate(() => {
        const video = document.querySelector('video');
        const visual = document.querySelector('.visual');
        const nav = document.querySelector('nav');
        const style = visual ? getComputedStyle(visual) : null;
        return {
          url: location.href,
          scrollY,
          viewport: [innerWidth, innerHeight],
          step: document.querySelector('[aria-current=step]')?.hash || null,
          visual: visual ? {
            cls: visual.className,
            mist: style.getPropertyValue('--mist'),
            raise: style.getPropertyValue('--raise')
          } : null,
          nav: nav ? getComputedStyle(nav).visibility + '/' + getComputedStyle(nav).opacity : null,
          video: video ? {
            src: video.currentSrc.split('/').pop(),
            paused: video.paused,
            time: +video.currentTime.toFixed(2),
            ready: video.readyState,
            seeking: video.seeking
          } : null,
          frames: document.querySelectorAll('.frame').length
        };
      }), 2000, 'renderer probe');
    } catch (e) {
      return { unresponsive: e.message };
    }
  }

  return async function step(name, fn, limit = 25000) {
    const started = Date.now();
    try {
      const result = await withTimeout(fn(), limit, 'step "' + name + '"');
      completed.push(name + ' (' + (Date.now() - started) + 'ms)');
      return result;
    } catch (err) {
      const elapsed = Date.now() - started;
      const state = await probe();
      const detail = {
        step: name,
        elapsedMs: elapsed,
        previous: completed.slice(-5),
        crashed,
        closed,
        pageErrors,
        failedRequests,
        console: log,
        state
      };
      const prefix = '[step "' + name + '" after ' + elapsed + 'ms] ';
      const suffix = '\nDiagnostics: ' + JSON.stringify(detail);
      throw new Error(prefix + err.message + suffix, { cause: err });
    }
  };
}

// Reuse one browser process per engine suite with fresh isolated BrowserContexts.
// Chromium uses the full headless channel so tests opening index.html never wedge
// chrome-headless-shell on software WebGL.
function createBrowserPool(engine, launchOptions = {}) {
  let pending = null;
  async function reset() {
    const current = pending;
    pending = null;
    if (current) {
      const browser = await current.catch(() => null);
      if (browser) await closeBrowser(browser);
    }
  }
  return {
    async get() {
      if (!pending) pending = engine.launch(launchOptions);
      const browser = await pending;
      if (!browser.isConnected()) {
        pending = engine.launch(launchOptions);
        return pending;
      }
      return browser;
    },
    reset,
    closeAll: reset
  };
}

async function openPage(t, pool, pageOptions = {}) {
  const browser = await pool.get();
  const context = await browser.newContext(pageOptions);
  let closed = false;
  const close = async () => {
    if (closed) return;
    closed = true;
    try {
      await withTimeout(context.close(), 10000, 'context.close');
    } catch (err) {
      let resetErr = null;
      try {
        await pool.reset();
      } catch (e) {
        resetErr = e;
      }
      if (resetErr) err.message += ' (pool reset also failed: ' + resetErr.message + ')';
      throw err;
    }
  };
  t.after(close);
  const page = await context.newPage();
  return {page, close};
}

// Playwright's WebKit for Windows stops a looping video at its end. Play on, as Safari does.
const keepLooping = page => page.addInitScript(() => {
  const pause = HTMLMediaElement.prototype.pause, asked = new WeakSet();
  HTMLMediaElement.prototype.pause = function () { asked.add(this); return pause.call(this); };
  document.addEventListener('play', event => asked.delete(event.target), true);
  document.addEventListener('pause', event => {
    if (event.target.loop && event.target.currentSrc && !asked.has(event.target)) event.target.play().catch(() => {});
  }, true);
});

const readme = readFileSync(join(__dirname, '..', '..', 'README.md'), 'utf8');
const comparison = benchmarkData(readme);
const root = join(__dirname, '..', 'dist');
const file = name => pathToFileURL(join(root, name)).href;
const read = name => readFileSync(join(root, name), 'utf8');
const origin = 'https://facet.candygoogy.dev/';
const pages = new Map([['index.html', origin], ['how-we-tested.html', origin + 'how-we-tested']]);

function release(version) {
  return {
    tag_name: 'v' + version, draft: false, prerelease: false,
    assets: [{name:'facet-setup-' + version + '.exe', state:'uploaded', size:7864320}]
  };
}

// Characters mapped by a WOFF2 font: decompress the table data and read its cmap.
function fontCharacters(file) {
  const font = readFileSync(file);
  assert.equal(font.toString('latin1', 0, 4), 'wOF2');
  let at = 48, cmap;
  const base128 = () => { let n = 0, b; do { b = font[at++]; n = n * 128 + (b & 127); } while (b & 128); return n; };
  const tables = [];
  for (let i = font.readUInt16BE(12); i--;) {
    const flags = font[at++], tag = flags & 63;
    if (tag === 63) at += 4;
    const length = base128(), version = flags >> 6;
    const transformed = tag === 10 || tag === 11 ? version !== 3 : version !== 0;
    tables.push({tag, length: transformed ? base128() : length});
  }
  const data = brotliDecompressSync(font.subarray(at, at + font.readUInt32BE(20)));
  let offset = 0;
  for (const table of tables) {
    if (table.tag === 0) cmap = data.subarray(offset, offset + table.length);
    offset += table.length;
  }
  const chars = new Set();
  for (let i = 0; i < cmap.readUInt16BE(2); i++) {
    const sub = cmap.readUInt32BE(8 + i * 8);
    const format = cmap.readUInt16BE(sub);
    if (format === 4) {
      const segments = cmap.readUInt16BE(sub + 6) / 2;
      for (let s = 0; s < segments; s++) {
        const word = column => cmap.readUInt16BE(sub + 14 + (column ? 2 : 0) + segments * 2 * column + s * 2);
        const [end, start, delta, range] = [0, 1, 2, 3].map(word);
        const at = sub + 16 + segments * 6 + s * 2 + range;
        for (let c = start; c <= end && c !== 0xffff; c++) {
          const glyph = range ? cmap.readUInt16BE(at + (c - start) * 2) : c;
          if (glyph && (glyph + delta) & 0xffff) chars.add(c);
        }
      }
    } else if (format === 12) {
      for (let g = 0; g < cmap.readUInt32BE(sub + 12); g++) {
        const group = sub + 16 + g * 12;
        for (let c = cmap.readUInt32BE(group); c <= cmap.readUInt32BE(group + 4); c++) chars.add(c);
      }
    }
  }
  return chars;
}

async function steadyExample(page, selector, interact) {
  await page.evaluate(async selector => {
    const section = document.querySelector(selector);
    section.scrollIntoView({block:'center',behavior:'instant'});
  }, selector);
  await page.waitForFunction(selector => [...document.querySelectorAll(selector+' img')]
    .every(img => img.complete && img.naturalWidth), selector);
  await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  const positions = () => page.evaluate(selector => {
    const parts = [selector,selector+' .about',selector+' .inspect',selector+' img','#speed','#faq','#get','footer'];
    return [scrollX,scrollY,document.documentElement.scrollWidth,document.body.scrollHeight,...parts.flatMap(part => {
      const {x,y,width,height} = document.querySelector(part).getBoundingClientRect();
      return [x,y,width,height];
    })];
  }, selector);
  assert.equal(await page.locator('nav [aria-current=location]').getAttribute('href'),'#features');
  const start = await positions();
  const check = async () => assert.deepEqual(await positions(),start,selector + ' moved at ' + page.viewportSize().width);
  await interact(check);
  await check();
}

async function inspectExample(page, selector, check) {
  const button = page.locator(selector + ' .inspect');
  await button.press('Enter');
  assert.equal(await button.getAttribute('aria-expanded'),'true');
  if (selector === '#text') {
    // Opacity isolates the fading group. It has to blend with the slip itself.
    const blend = await page.locator('.picked').evaluate(el => getComputedStyle(el).mixBlendMode);
    assert.equal(blend,'multiply');
  }
  await check();
  const next = page.locator(selector + ' .caption button');
  await next.click();
  assert.equal(await page.locator(selector).getAttribute('data-step'),'2');
  await check();
  await page.keyboard.press('Escape');
  assert.equal(await button.getAttribute('aria-expanded'),'false');
  await check();
}

// Sample both clocks at the handover. On a slow frame the previous
// animation callback can be over 100 ms before the full video starts.
const watchHandover = page => page.evaluate(() => {
  const old = document.querySelector('video'), remove = old.removeAttribute;
  old.removeAttribute = function (name) {
    if (name === 'src') {
      const full = document.querySelectorAll('video')[1];
      const length = full.duration;
      window.handoverGap = Math.abs((old.currentTime - full.currentTime + length * 1.5) % length - length / 2);
    }
    return remove.call(this, name);
  };
});

function registerSharedEngineTests(engine, pool) {
  const fullChromium = engine === chromium ? {channel:'chromium'} : {};

  test(engine.name() + ' keeps the theme button live through a fade and respects reduced motion', async t => {
    const {page} = await openPage(t, pool, {colorScheme:'light',viewport:{width:320,height:568}});
    await page.goto(file('how-we-tested.html'));
    await page.evaluate(() => document.fonts.ready);
    const button = page.locator('#theme');
    await button.focus();
    await page.waitForFunction(() => getComputedStyle(document.querySelector('.hint')).opacity === '1');
    const hint = await page.locator('.hint').boundingBox();
    assert.ok(hint.x >= 0 && hint.x + hint.width <= 320);
    assert.deepEqual(await page.locator('.hint span').allTextContents(),['System','Light']);
    await page.keyboard.press('Escape');
    await page.waitForFunction(() => getComputedStyle(document.querySelector('.hint')).opacity === '0');

    const result = await page.evaluate(async () => {
      const root = document.documentElement, button = document.querySelector('#theme');
      const palette = () => root.getAnimations().find(a => a.transitionProperty === '--bg');
      const icon = () => button.querySelector('.modes').getAnimations({subtree:true});
      const colour = () => getComputedStyle(document.body).backgroundColor;
      const start = colour(), hint = button.querySelector('.hint');
      const width = hint.offsetWidth;
      button.click(); // System is already light. Only the icon should move.
      const same = [!!palette(),icon().length > 0,colour() === start,hint.offsetWidth === width];
      button.click();
      const fade = palette();
      if (!fade) throw Error('missing palette transition');
      const rect = button.getBoundingClientRect();
      const live = button.contains(document.elementFromPoint(rect.x + rect.width/2,rect.y + rect.height/2));
      await fade.finished;
      const changed = colour() !== start;
      for (let i = 0; i < 4; i++) button.click();
      await Promise.all(root.getAnimations().map(a => a.finished));
      return {same,live,changed,choice:root.dataset.choice,restored:colour() === start};
    });
    assert.deepEqual(result,{same:[false,true,true,true],live:true,changed:true,choice:'system',restored:true});
    await page.emulateMedia({reducedMotion:'reduce',colorScheme:'dark'});
    await page.waitForFunction(() => document.documentElement.dataset.theme === 'dark');
    await button.press('Enter');
    assert.equal(await button.getAttribute('aria-label'),'Light theme. Switch to dark');
    assert.deepEqual(await page.evaluate(() => [document.documentElement.dataset.theme,
      document.documentElement.getAnimations().length,document.querySelector('.modes').getAnimations({subtree:true}).length]),
      ['light',0,0]);
  });

  test(engine.name() + ' falls back to one screen if the story script fails', async t => {
    const {page} = await openPage(t, pool, {viewport:{width:1440,height:900}});
    await page.addInitScript(() => {
      const proto = HTMLScriptElement.prototype;
      const src = Object.getOwnPropertyDescriptor(proto,'src');
      Object.defineProperty(proto,'src',{...src, set(url) {
        src.set.call(this, url.includes('/motion.') ? 'missing.js' : url);
      }});
    });
    await page.goto(file('index.html'));
    await page.waitForFunction(() => document.documentElement.classList.contains('story-failed'));
    assert.equal(await page.locator('.rail').isVisible(),false);
    assert.equal(await page.locator('nav a').first().getAttribute('href'),'#top');
    assert.equal(await page.locator('nav a').first().innerText(),'Overview');
    assert.equal(await page.locator('.story').evaluate(el => el.offsetHeight),900);
  });

  test(engine.name() + ' keeps the phone hero in normal flow without loading the shortcut scene', async t => {
    const {page} = await openPage(t, pool, {viewport:{width:402,height:674},hasTouch:true});
    const assets = [];
    page.on('request', request => {
      if (/\/(motion\.|hardware\.|three\.|shortcut[-.])/.test(request.url())) assets.push(request.url());
    });
    await page.goto(file('index.html'));
    await page.evaluate(() => document.fonts.ready);
    const measure = () => page.evaluate(() => {
      const box = selector => document.querySelector(selector).getBoundingClientRect();
      const title = box('h1'), style = getComputedStyle(document.querySelector('h1'));
      return {
        lines:Math.round((title.height - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom)) / parseFloat(style.lineHeight)),
        top:title.top, header:box('header').bottom, end:box('#features').top,
        visible:box('.stage .primary').height >= 44 && box('.stage .source').height >= 44 &&
          box('.stage .version').bottom <= box('#features').top,
        fits:document.documentElement.scrollWidth <= innerWidth && box('.stage .source').right <= innerWidth,
        static:getComputedStyle(document.querySelector('.stage')).position === 'static',
        hidden:['.rail','.visual','.stage article:nth-of-type(2)'].every(s => !box(s).width)
      };
    });
    const first = await measure();
    assert.ok(first.end < 450,'demo section starts at ' + first.end);
    for (const [width,height] of [[402,757],[402,674],[320,568],[375,633],[390,844],[430,932],
      [500,420],[568,320],[667,375],[844,390],[932,430],[402,674]]) {
      await page.setViewportSize({width,height});
      const layout = await measure();
      assert.equal(layout.lines,2,width + 'px title');
      assert.ok(layout.top >= layout.header && layout.visible && layout.fits && layout.static && layout.hidden,
        width + 'x' + height + ' ' + JSON.stringify(layout));
      if (width === 402) assert.deepEqual(layout,first);
      if (width >= 550 && width > height) assert.ok(await page.evaluate(() => {
        const size = s => parseFloat(getComputedStyle(document.querySelector(s)).fontSize);
        return size('#features-title') < size('h1') && size('#features-title') <= 32;
      }));
    }
    await page.evaluate(() => scrollTo({top:125,behavior:'instant'}));
    assert.equal((await measure()).top,first.top-125);
    assert.deepEqual(assets,[]);
    await page.locator('#menu').click();
    const overview = page.locator('nav a').first();
    assert.equal(await overview.innerText(),'Overview');
    assert.equal(await overview.getAttribute('href'),'#top');
    await overview.click();
    await page.waitForFunction(() => scrollY === 0);
    await page.goto(file('how-we-tested.html'));
    assert.equal(await overview.getAttribute('href'),'index.html#top');
  });

  test(engine.name() + ' restores the intro when switching between a phone and tablet', async t => {
    const {page} = await openPage(t, pool, {viewport:{width:402,height:674},hasTouch:true});
    await page.addInitScript(() => { HTMLCanvasElement.prototype.getContext = () => null; });
    await page.goto(file('index.html'));
    for (const inFlight of [false,false,true]) {
      await page.setViewportSize({width:768,height:1024});
      // On the second visit the marks already have positions. WebKit can lay
      // them out before it delivers the media query change to the menu.
      await page.waitForFunction(() => document.getElementById('copied').offsetTop > 0 &&
        document.querySelector('nav a').getAttribute('href') === '#capture' &&
        document.querySelector('.steps [aria-current=step]')?.hash === '#top');
      // WebKit can deliver the first scroll of a jump after the resize.
      if (inFlight) await page.evaluate(() => {
        const hold = event => event.stopImmediatePropagation();
        addEventListener('scroll', hold, true);
        addEventListener('resize', () => removeEventListener('scroll', hold, true), {once:true});
      });
      await page.locator('.steps a').last().tap();
      if (inFlight) await page.waitForFunction(() => scrollY > 0);
      else await page.waitForSelector('.visual.copied');
      await page.setViewportSize({width:402,height:674});
      await page.waitForFunction(() => scrollY === 0 && document.querySelector('nav a').hash === '#top');
      await page.locator('h1').waitFor();
      assert.equal(await page.locator('.stage article').first().evaluate(el => el.inert),false);
      assert.equal(await page.locator('.rail').isVisible(),false);
    }
    await page.evaluate(() => document.getElementById('features').scrollIntoView({behavior:'instant'}));
    await page.waitForFunction(() => document.querySelector('nav [aria-current]')?.hash === '#features');
    await page.setViewportSize({width:768,height:1024});
    await page.waitForFunction(() => Math.abs(document.getElementById('features').getBoundingClientRect().top -
      document.querySelector('header').offsetHeight) <= 1);
    await page.evaluate(() => document.getElementById('text').scrollIntoView({behavior:'instant'}));
    // Repeat across widths with different line wraps and fractional anchor
    // positions. WebKit can deliver the clamped scroll event before resize.
    for (const [width,height] of [[390,844],[768,1024],[368,844],[768,1024],[372,844],[768,1024]]) {
      await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
      await page.setViewportSize({width,height});
      await page.waitForFunction(() => Math.abs(document.getElementById('text').getBoundingClientRect().top -
        document.querySelector('header').offsetHeight) <= 1, null, {timeout:3000});
    }
  });

  if (engine === chromium || engine === webkit) {
    test(engine.name() + ' keeps the step controls at the visible bottom on a narrow scrolling layout', async t => {
      const {page} = await openPage(t, pool, {viewport:{width:384,height:672}});
      await page.goto(file('index.html'));
      await page.evaluate(() => document.fonts.ready);
      await page.waitForFunction(() => document.querySelector('#copied').offsetTop > 0);
      // A replaced style block loads its font again. Until then the page uses the
      // fallback font, which can make the text a pixel shorter.
      const fonts = () => page.evaluate(async () => {
        document.body.getBoundingClientRect();
        await document.fonts.ready;
      });
      // Headless browsers have no toolbar. Hold the small and large heights fixed
      // while the actual viewport (and therefore dvh) grows and shrinks.
      await page.evaluate(() => {
        const style = document.querySelector('style');
        style.textContent = style.textContent.replace(/([\d.]+)([sl])vh/g,
          (_,n,unit) => n * (unit === 's' ? 672 : 782) / 100 + 'px');
      });
      await fonts();
      const measure = () => page.evaluate(() => {
        const box = selector => document.querySelector(selector).getBoundingClientRect();
        return {
          bottom:innerHeight - box('.rail').bottom,
          next:innerHeight - box('.next').bottom,
          steps:innerHeight - box('.steps').bottom,
          scene:[box('.visual').top,box('.visual').height],
          stops:[...document.querySelectorAll('.mark')].map(mark => mark.offsetTop),
          features:document.querySelector('#features').offsetTop
        };
      });
      for (const id of ['top','copied']) {
        await page.evaluate(id => document.getElementById(id).scrollIntoView({behavior:'instant'}),id);
        await page.waitForFunction(id => document.querySelector('[aria-current=step]').hash === '#' + id,id);
        const original = await measure();
        assert.ok(original.bottom >= 0 && original.bottom < 20);
        for (const height of [727,782,727,672]) {
          await page.setViewportSize({width:384,height});
          assert.deepEqual(await measure(),original);
          await page.evaluate(() => new Promise(requestAnimationFrame));
          assert.deepEqual(await measure(),original);
        }
      }
      const leave = offset => page.evaluate(async offset => {
        const last = document.getElementById('copied').getBoundingClientRect().top + scrollY;
        scrollTo({top:last + offset,behavior:'instant'});
        await new Promise(requestAnimationFrame);
        await new Promise(requestAnimationFrame);
      },offset);
      // Focus keeps the row visible across the fade boundary, with no jump.
      await page.setViewportSize({width:384,height:727});
      await page.locator('.steps a').last().focus();
      await leave(594);
      const before = await measure();
      await leave(595);
      assert.equal((await measure()).steps,before.steps + 1);
      await leave(0);
      await page.evaluate(() => document.activeElement.blur());
      // A browser can hold dvh until the toolbar finishes moving. The links must
      // track the real midpoint and follow the stage as soon as it scrolls away.
      const pinned = await measure();
      await page.evaluate(() => {
        const style = document.querySelector('style');
        style.textContent = style.textContent.replaceAll('100dvh','672px');
      });
      await fonts();
      for (const height of [727,782,727]) {
        await page.setViewportSize({width:384,height});
        assert.deepEqual(await measure(),pinned);
      }
      for (const offset of [25,100,25,0]) {
        await leave(offset);
        const now = await measure();
        assert.ok(Math.abs(now.next - pinned.next - offset) < 1);
        assert.equal(now.steps,now.next);
      }
      // The compositor can scroll the page before JS gets the scroll event.
      // Even then the strip must travel with the following section in both directions.
      const gaps = await page.evaluate(async () => {
        const rail = document.querySelector('.rail'), features = document.querySelector('#features');
        const start = scrollY;
        const hold = event => event.stopImmediatePropagation();
        window.addEventListener('scroll',hold,true);
        const gaps = [];
        try {
          for (const offset of [0,64,195,126,0]) {
            scrollTo({top:start + offset,behavior:'instant'});
            await new Promise(requestAnimationFrame);
            gaps.push(features.getBoundingClientRect().top - rail.getBoundingClientRect().bottom);
          }
        } finally {
          window.removeEventListener('scroll',hold,true);
        }
        return gaps;
      });
      assert.ok(Math.max(...gaps) - Math.min(...gaps) <= 1, 'strip drifted ' + gaps);
    });

    test(engine.name() + ' reveals focused controls and updates the sticky offset on short screens', async t => {
      const {page} = await openPage(t, pool, {viewport:{width:844,height:260}});
      await page.addInitScript(() => { HTMLCanvasElement.prototype.getContext = () => null; });
      await page.goto(file('index.html'));
      await page.evaluate(() => document.fonts.ready);
      // Both sizes use the 320px minimum. Only the sticky top changes.
      const last = await page.locator('#copied').evaluate(el => el.offsetTop);
      for (const height of [260,320,260]) {
        await page.setViewportSize({width:844,height});
        const bounds = await page.evaluate(async () => {
          await new Promise(requestAnimationFrame);
          await new Promise(requestAnimationFrame);
          return [scrollY,document.querySelector('.next').getBoundingClientRect().bottom,
            document.getElementById('copied').offsetTop];
        });
        assert.deepEqual(bounds,[0,320,last - (height - 260)]);
      }
      // Focusing the link may scroll the page. Do this after checking the initial positions.
      await page.setViewportSize({width:375,height:410});
      await page.locator('.next').focus();
      await page.waitForFunction(() => {
        const next = document.querySelector('.next'), box = next.getBoundingClientRect();
        return next === document.activeElement && box.top >= document.querySelector('header').getBoundingClientRect().bottom
          && box.bottom <= innerHeight;
      },null,{timeout:3000});
    });

    test(engine.name() + ' keeps the intro controls in view in wide compact windows', async t => {
      const {page} = await openPage(t, pool, {viewport:{width:890,height:390}});
      await page.addInitScript(() => { HTMLCanvasElement.prototype.getContext = () => null; });
      await page.goto(file('index.html'));
      await page.evaluate(() => document.fonts.ready);
      const bounds = await page.evaluate(() => {
        const box = selector => document.querySelector(selector).getBoundingClientRect();
        return [box('.bar').bottom,box('h1').top,box('.stage .links').bottom,box('.next').top,box('.next').bottom];
      });
      const [bar,title,buttons,top,bottom] = bounds;
      assert.ok(bar <= title && buttons <= top && bottom <= 390, 'intro fits ' + bounds);
      await page.locator('.steps a').last().click();
      await page.waitForSelector('.visual.copied');
      await page.evaluate(() => scrollBy({top:innerHeight * .8,behavior:'instant'}));
      await page.waitForSelector('.rail.faded');
    });

    test(engine.name() + ' fades the map and step links only as the narrow intro scrolls away', async t => {
      const {page} = await openPage(t, pool, {viewport:{width:402,height:680}});
      await page.addInitScript(() => { HTMLCanvasElement.prototype.getContext = () => null; });
      await page.goto(file('index.html'));
      await page.waitForFunction(() => document.querySelector('#copied').offsetTop > 0);
      const leave = fraction => page.evaluate(async fraction => {
        const rail = document.querySelector('.rail'), map = document.querySelector('.visual');
        const start = document.getElementById('copied').getBoundingClientRect().top + scrollY;
        scrollTo({top:start + innerHeight * fraction,behavior:'instant'});
        await new Promise(requestAnimationFrame);
        await new Promise(requestAnimationFrame);
        return [+getComputedStyle(map).opacity,+getComputedStyle(rail).opacity,getComputedStyle(rail).pointerEvents];
      },fraction);
      assert.deepEqual(await leave(0),[1,1,'auto']);
      await page.waitForSelector('.visual.copied');
      const [map,links] = await leave(.45);
      assert.ok(0 < map && map < links && links < 1,'map fades first ' + [map,links]);
      assert.deepEqual(await leave(.8),[0,0,'none']);
      await page.locator('.steps a').last().focus();
      assert.equal(await page.locator('.rail').evaluate(el => getComputedStyle(el).opacity),'1');
      assert.deepEqual(await leave(0),[1,1,'auto']);
      await page.locator('.next').click();
      await page.waitForURL(/#features$/);
    });
  }

  test(engine.name() + ' moves the highlight with the text before another frame can draw', async t => {
    const {page} = await openPage(t, pool, {viewport:{width:1000,height:800},reducedMotion:'reduce'});
    await page.goto(file('how-we-tested.html'));
    await page.evaluate(() => document.fonts.ready);
    const heading = page.locator('#results-title');
    const size = () => page.evaluate(() => [document.documentElement.scrollWidth,document.documentElement.scrollHeight]);
    const before = await size();
    await heading.evaluate(el => getSelection().selectAllChildren(el));
    await page.waitForSelector('.selection span');
    const offset = await heading.evaluate(el => {
      const pill = document.querySelector('.selection span');
      const gap = () => pill.getBoundingClientRect().top - el.getBoundingClientRect().top;
      const start = gap();
      scrollBy({top:120,behavior:'instant'});
      return gap() - start;
    });
    assert.ok(Math.abs(offset) < 1, 'highlight drifted by ' + offset + ' px');
    assert.deepEqual(await size(),before);
  });

  test(engine.name() + ' marks each printed word on the slip without touching its neighbours', async t => {
    // Ink extents measured from pickup-slip.png, independent of the recognition
    // boxes. Each row has its top, bottom and the horizontal extent of each word.
    const ink = [
      [53,104,[59,205],[220,379],[390,481],[497,627],[639,759]],
      [132,176,[58,114],[124,339],[353,480],[496,686],[699,783],[795,888]],
      [241,292,[56,265],[278,785]],
      [316,372,[59,211],[222,348],[365,454],[469,560],[578,678],[687,766]],
      [430,474,[59,160],[174,273],[287,334],[345,541],[556,692]]
    ];
    const {page} = await openPage(t, pool, {reducedMotion:'reduce'});
    await page.goto(file('index.html'));
    await page.evaluate(() => document.fonts.ready);
    const slip = page.locator('.extract');
    for (const width of [320,390,1440,2560]) {
      await page.setViewportSize({width,height:900});
      await slip.evaluate(el => el.scrollIntoView({block:'center',behavior:'instant'}));
      const box = await slip.boundingBox();
      const x = n => box.x + n * box.width / 1080;
      const y = n => box.y + n * box.height / 520;
      for (const [top,bottom,...words] of ink) {
        for (const [i,[start,end]] of words.entries()) {
          await page.mouse.dblclick(x((start+end)/2),y((top+bottom)/2));
          const marks = await slip.locator('.picked span').evaluateAll(rows =>
            rows.map(row => row.getBoundingClientRect()).filter(rect => rect.width).map(rect => rect.toJSON()));
          assert.equal(marks.length,1);
          const [{left,right,top:above,bottom:below}] = marks;
          const where = width + 'px, word at ' + [start,top];
          assert.ok(left < x(start) && right > x(end) && above < y(top) && below > y(bottom), 'cut ' + where);
          assert.ok(!i || left > x(words[i-1][1]), 'covered previous word at ' + where);
          assert.ok(i === words.length-1 || right < x(words[i+1][0]), 'covered next word at ' + where);
        }
      }
    }
  });

  test(engine.name() + ' copies what was last marked on the slip', async t => {
    const {page} = await openPage(t, pool, {reducedMotion:'reduce'});
    await page.goto(file('index.html'));
    await page.evaluate(() => document.fonts.ready);
    await page.locator('#text .about strong').evaluate(el => getSelection().selectAllChildren(el));
    const slip = page.locator('.extract');
    await slip.evaluate(el => el.scrollIntoView({block:'center',behavior:'instant'}));
    const box = await slip.boundingBox();
    const code = [box.x+box.width*.37,box.y+box.height*.65];
    await page.mouse.dblclick(...code);
    const copy = () => page.evaluate(() => {
      // Only a synthetic event. No access to the system clipboard.
      const event = new Event('copy', {bubbles:true,cancelable:true});
      const data = {};
      event.clipboardData = {setData(type,value) { data[type] = value; }};
      document.activeElement.dispatchEvent(event);
      return [event.defaultPrevented,data,getSelection().toString()];
    });
    assert.deepEqual(await copy(),[true,{'text/plain':'739'},'']);
    // A press gives it the focus for the arrow keys, without the keyboard's frame.
    assert.deepEqual(await slip.evaluate(el => [el.matches(':focus'),el.matches(':focus-visible')]),[true,false]);
    await slip.press('Shift+ArrowRight');
    assert.deepEqual(await copy(),[true,{'text/plain':'739 418'},'']);
    // A click never leaves a word marked, on the selection or away from it.
    for (const at of [code,[box.x+box.width*.28,box.y+box.height*.14]]) {
      await page.mouse.click(...at);
      assert.deepEqual(await copy(),[false,{},'']);
    }
    // A drag in the margin stays on its line. A plain click there clears it.
    await page.mouse.move(box.x+box.width*.28,box.y+box.height*.14);
    await page.mouse.down();
    await page.mouse.move(box.x+box.width*.96,box.y+box.height*.14);
    await page.mouse.up();
    assert.deepEqual(await copy(),[true,{'text/plain':'Locker 14B, North Quay'},'']);
    await page.mouse.click(box.x+box.width*.96,box.y+box.height*.14);
    assert.deepEqual(await copy(),[false,{},'']);
    // Drag below the last line. WebKit can start a second, native range
    // through the instructions and transcript even with pointer capture.
    await page.mouse.move(box.x+box.width*.3,box.y+box.height*.65);
    await page.mouse.down();
    await page.mouse.move(box.x+box.width*.2,box.y+box.height+16,{steps:6});
    await page.mouse.up();
    const tail = 'code: 739 418 (Bay C3)\nHold until 14 October, 20:00';
    assert.deepEqual(await copy(),[true,{'text/plain':tail},'']);
    await page.locator('.select-all').click();
    const [handled,all] = await copy();
    assert.ok(handled);
    assert.match(all['text/plain'],/^Parcel Locker[^]*20:00$/);
    await page.getByRole('button',{name:'Clear',exact:true}).click();
    assert.equal(await page.locator('#text output').textContent(),'');
    assert.deepEqual(await copy(),[false,{},'']);
    await slip.press('Home');
    assert.deepEqual(await copy(),[true,{'text/plain':'Parcel'},'']);
    await page.locator('#text h2').click();
    assert.deepEqual(await copy(),[false,{},'']);
  });

  test(engine.name() + ' keeps the page still while selecting words and inspecting the parcel slip', async t => {
    const {page} = await openPage(t, pool, {reducedMotion:'reduce', hasTouch:true});
    await page.goto(file('index.html'));
    await page.evaluate(() => document.fonts.ready);
    const slip = page.locator('.extract');
    const text = page.locator('.transcript output');
    const full = 'Parcel Locker 14B, North Quay\n42 Alderford Road, Portvale PV4 2NT\n' +
      'Tracking: AF-4082-9174-6620\nPickup code: 739 418 (Bay C3)\nHold until 14 October, 20:00';
    for (const [width,height] of [[390,844],[1440,900],[1920,1080],[2560,1440]]) {
      await page.setViewportSize({width,height});
      await steadyExample(page, '#text', async check => {
        await inspectExample(page, '#text', check);
        const box = await slip.boundingBox();
        const point = (x,y) => [box.x+box.width*x,box.y+box.height*y];
        // The code is marked when the page opens, and again after Select all below.
        await page.touchscreen.tap(...point(.37,.65));
        assert.equal(await text.textContent(),'');
        await page.touchscreen.tap(...point(.37,.65));
        assert.equal(await text.textContent(),'739');
        // A tap that rolls down a little still counts, and so does each of two quick ones.
        await slip.evaluate((el,[clientX,clientY]) => {
          const send = (type,y = 0,extra = {}) => el.dispatchEvent(new PointerEvent(type,
            {pointerId:71,pointerType:'touch',isPrimary:true,bubbles:true,clientX,clientY:clientY+y,...extra}));
          el.setPointerCapture = () => {};
          for (const y of [4,4,0,0]) { send('pointerdown'); send('pointermove',y); send('pointerup',y); }
          el.dispatchEvent(new MouseEvent('dblclick',{bubbles:true,clientX,clientY}));
          delete el.setPointerCapture;
        },point(.24,.14));
        assert.equal(await text.textContent(),'');
        await page.touchscreen.tap(...point(.37,.65));
        assert.equal(await text.textContent(),'739');
        await check();
        await page.mouse.move(...point(.1,.14));
        await page.mouse.down();
        for (const [x,y] of [[.8,.29],[.51,.49],[.67,.66],[.6,.86]]) {
          await page.mouse.move(...point(x,y));
          await check();
        }
        assert.equal(await text.textContent(),full);
        await page.mouse.move(...point(.1,.14));
        await page.mouse.up();
        assert.equal(await text.textContent(),'Parcel');
        await slip.press('Shift+End');
        assert.equal(await text.textContent(),full);
        await slip.press('ArrowUp');
        assert.equal(await text.textContent(),'Pickup code: 739 418 (Bay C3)');
        await page.locator('.select-all').click();
        assert.equal(await text.textContent(),full);
        await check();
      });
    }
  });

  test(engine.name() + ' wheel steps through the intro and releases the page', async t => {
    const {page} = await openPage(t, pool, {viewport:{width:1440,height:900}});
    // Exercise the same motion controller without a software 3D render on CI.
    await page.addInitScript(() => { HTMLCanvasElement.prototype.getContext = () => null; });
    const pictures = [];
    page.on('request', request => {
      const name = /(shortcut|desk-board|desk-map|map-\w+)(-1200)?\.webp$/.exec(request.url());
      if (name) pictures.push(name[0]);
    });
    await page.goto(file('index.html'));
    await page.mouse.move(700,400);
    const land = id => page.waitForFunction(id => {
      const current = document.querySelector('[aria-current=step]');
      return current?.hash === '#' + id && Math.abs(document.getElementById(id).getBoundingClientRect().top) <= 1;
    }, id, {timeout:8000});
    const stills = {desk:'desk-map', select:'map-selected', copied:'map-copied'};
    for (const id of ['capture','press','desk','select','copied']) {
      await page.mouse.wheel(0,120);
      await land(id);
      if (stills[id]) {
        await page.waitForFunction(name => {
          const img = document.querySelector('.still img');
          return img.src.endsWith('/' + name + '.webp') && img.currentSrc.includes('/' + name) && img.complete && img.naturalWidth > 0;
        }, stills[id]);
      }
    }
    await page.waitForSelector('.visual.copied');
    // One picture for each pose, and never the full opening again on the way to the next.
    // Firefox reports no image requests for local files.
    if (engine !== firefox) assert.deepEqual([...new Set(pictures)], ['shortcut-1200.webp','desk-board.webp','desk-map-1200.webp','map-selected-1200.webp','map-copied-1200.webp']);
    await page.mouse.wheel(0,120);
    await page.waitForFunction(() => document.querySelector('#features').getBoundingClientRect().top < innerHeight - 1);
    await page.evaluate(() => document.getElementById('copied').scrollIntoView({behavior:'instant'}));
    await page.mouse.wheel(0,-120);
    await land('select');

    const nativeScroll = inputs => page.evaluate(inputs => inputs.map(init =>
      document.querySelector('.stage').dispatchEvent(
        new WheelEvent('wheel', {cancelable:true,deltaY:120,...init}))), inputs);
    // A quick change of direction should undo just the last notch.
    await nativeScroll([-1,-1,1].map(deltaY => ({deltaMode:1,deltaY})));
    await land('desk');
    // A burst can queue the end, but must not hand off halfway there.
    assert.deepEqual(await nativeScroll([{}, {}, {}, {}]), [false,false,false,false]);
    await land('copied');
    await page.mouse.wheel(0,-120);
    await land('select');
    const inputs = [{ctrlKey:true}, {shiftKey:true}, {deltaY:3}, {}, {deltaX:90}];
    assert.deepEqual(await nativeScroll(inputs), inputs.map(() => true));
  });

  test(engine.name() + ' 3D story layout, canvas framing and step transitions', async t => {
    // The headless shell renders WebGL in software. Chromium's new headless
    // mode uses the GPU where there is one, without opening a window.
    const {page} = await openPage(t, pool, { viewport: {width:440,height:956}, hasTouch:false });
    page.setDefaultTimeout(20000);
    const step = trackSteps(page);
    const errors = [];
    page.on('pageerror', e => errors.push(e.message));
    page.on('console', message => {
      if (/Using the stills for the shortcut sequence|Shader Error/.test(message.text())) {
        errors.push(message.text());
      }
    });
    const jump = id => page.evaluate(id => {
      document.getElementById(id).scrollIntoView({behavior:'instant'});
    }, id);
    const atStep = id => step('jump to #' + id, async () => {
      await jump(id);
      await page.waitForFunction(id => document.querySelector('[aria-current=step]').hash === '#' + id, id);
    });

    await step('goto index.html', () => page.goto(file('index.html')));
    await step('fonts ready', () => page.evaluate(() => document.fonts.ready));
    await atStep('press');
    await step('measure narrow layout gaps', async () => {
      const space = await page.evaluate(() => {
        const box = selector => document.querySelector(selector).getBoundingClientRect();
        const text = box('.stage article:not([inert])');
        return [text.top - box('header').bottom, box('.visual').top - text.bottom];
      });
      for (const gap of space) assert.ok(gap > 10 && gap < 120, 'narrow gap ' + gap);
      // The 3D reaches into the space under a short caption, but not behind its text.
      const reach = await page.evaluate(() => document.querySelector('.stage article:not([inert]) > :last-child').getBoundingClientRect().bottom
        - document.querySelector('.visual canvas').getBoundingClientRect().top);
      assert.ok(reach > -60 && reach < 8, 'canvas starts ' + reach);
    });
    // Its picture has the canvas's shape. A browser without WebGL keeps the still, in the
    // same place.
    await step('probe WebGL2 and canvas aspect', async () => {
      if (await hasWebGL2(page)) {
        await page.waitForSelector('.visual.ready', {state:'attached'});
        const [drawn, shown] = await page.evaluate(() => {
          const canvas = document.querySelector('.visual canvas');
          return [canvas.width / canvas.height, canvas.clientWidth / canvas.clientHeight];
        });
        assert.ok(Math.abs(drawn - shown) < .01, 'drawn ' + drawn + ', shown ' + shown);
      } else {
        assert.ok(await page.locator('.still img').isVisible());
      }
    });
    // The mist ends near the top of the frame over the keys and is above the canvas at the
    // desk. The later steps sit midway between their caption and the end of the frame.
    const settled = (label, mist, middle) => step('settle mist at ' + label, () => page.waitForFunction(([mist, middle]) => {
      const box = el => el.getBoundingClientRect();
      const view = document.querySelector('.visual'), frame = box(view);
      const style = getComputedStyle(view), raise = parseFloat(style.getPropertyValue('--raise'));
      const caption = box(document.querySelector('.stage article:not([inert])'));
      const off = (caption.bottom + frame.bottom + 20) / 2 - (frame.top + frame.height / 2 - raise);
      return Math.abs(style.getPropertyValue('--mist') - mist) < .001
        && (middle ? raise > 5 && Math.abs(off) < 1 : raise === 0);
    }, [mist, middle]));
    await settled('#press', .08, false);
    await atStep('desk');
    await settled('#desk', -.2, true);
    await atStep('select');
    await settled('#select', -.2, true);
    await atStep('press');
    await settled('#press (return)', .08, false);
    await atStep('copied');
    await step('wait for .visual.copied', () => page.waitForSelector('.visual.copied'));
    await settled('#copied', -.2, true);
    await step('3D canvas readback', async () => {
      if (await page.locator('.visual.ready').count()) {
        // The camera moves the drawn map up by the same distance. Read it right after a new
        // drawing, in the same frame. The map hangs 2.7% of the frame below its middle.
        const [middle, wanted, height] = await page.evaluate(() => new Promise((resolve, reject) => {
          const timer = setTimeout(() => reject(new Error('3D canvas readback timed out waiting for animation frame')), 15000);
          dispatchEvent(new Event('resize'));
          requestAnimationFrame(() => {
            clearTimeout(timer);
            const canvas = document.querySelector('.visual canvas'), view = document.querySelector('.visual');
            const copy = document.createElement('canvas');
            copy.width = 100;
            copy.height = canvas.clientHeight;
            const ctx = copy.getContext('2d', {willReadFrequently:true});
            ctx.drawImage(canvas, 0, 0, copy.width, copy.height);
            const {data} = ctx.getImageData(20, 0, 1, copy.height);
            const rows = Array.from({length:copy.height}, (_, y) => y).filter(y => data[y*4+3] > 250);
            const raise = parseFloat(getComputedStyle(view).getPropertyValue('--raise'));
            resolve([(rows[0] + rows.at(-1)) / 2, canvas.clientHeight - view.clientHeight * .473 - raise, rows.length]);
          });
        }));
        assert.ok(height > 100 && Math.abs(middle - wanted) < 5, 'map drawn at ' + middle + ', wanted ' + wanted + ', ' + height + ' px high');
      }
    });
    await step('check console and page errors', () => { assert.deepEqual(errors, []); });
  });

  test(engine.name() + ' waits for half the phone player before autoplay and honors an explicit play', async t => {
    const {page} = await openPage(t, pool, {viewport:{width:402,height:674},hasTouch:true});
    await page.goto(file('index.html'));
    await page.evaluate(() => document.fonts.ready);
    await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
    const box = await page.locator('.player').boundingBox();
    assert.ok(box.y < 674 && box.y + box.height / 2 > 674);
    assert.ok(await page.locator('video').evaluate(v => v.paused && !v.currentSrc && !v.src));
    await page.evaluate(() => document.querySelector('.movie').click());
    await page.waitForFunction(() => document.querySelector('video').currentTime > 0);
    await page.evaluate(() => document.querySelector('#speed').scrollIntoView({behavior:'instant'}));
    await page.waitForFunction(() => document.querySelector('video').paused);
    await page.evaluate(() => document.querySelector('#features').scrollIntoView({behavior:'instant'}));
    await page.waitForFunction(() => !document.querySelector('video').paused);
  });

  test(engine.name() + ' remembers the first seek before playback with reduced motion', async t => {
    const {page} = await openPage(t, pool, {viewport:{width:402,height:757},hasTouch:true,reducedMotion:'reduce'});
    await page.goto(file('index.html') + '#features');
    await page.locator('.transport input').tap();
    await page.waitForFunction(() => {
      const v = document.querySelector('video');
      return v.paused && Math.abs(v.currentTime / v.duration - .5) < .02;
    }, null, {timeout:5000});
    await page.locator('.movie').tap();
    await page.waitForFunction(() => !document.querySelector('video').paused);
    assert.ok(await page.locator('video').evaluate(v => v.currentTime >= v.duration * .48));
  });

  test(engine.name() + ' keeps the speed controls still for every reading', async t => {
    const {page} = await openPage(t, pool, {viewport:{width:430,height:932},hasTouch:true});
    await page.goto(file('index.html') + '#speed');
    await page.evaluate(() => document.fonts.ready);
    for (const width of [320,375,390,392,402,430,480,600,844,1440]) {
      await page.setViewportSize({width,height:844});
      const result = await page.evaluate(() => {
        const toggle = document.querySelector('.settings input');
        const metric = document.querySelector('.metric');
        const positions = [];
        for (const control of [metric.firstElementChild,toggle,metric.lastElementChild,toggle,metric.firstElementChild]) {
          control.click();
          const rect = toggle.getBoundingClientRect();
          positions.push(rect.top + scrollY);
        }
        return {positions, fits:document.documentElement.scrollWidth <= innerWidth,
          aligned:Math.abs(metric.getBoundingClientRect().top - toggle.parentElement.getBoundingClientRect().top) < 6};
      });
      assert.equal(new Set(result.positions).size,1,width + 'px ' + JSON.stringify(result));
      assert.ok(result.fits && result.aligned, width + 'px ' + JSON.stringify(result));
    }
  });

  test(engine.name() + ' navigation, demos, speed comparison and methodology page', async t => {
    const {page} = await openPage(t, pool, { viewport: {width:440,height:956}, hasTouch:true });
    page.setDefaultTimeout(20000);
    const step = trackSteps(page);
    const errors = [];
    page.on('pageerror', e => errors.push(e.message));
    page.on('console', message => {
      if (/Using the stills for the shortcut sequence|Shader Error/.test(message.text())) {
        errors.push(message.text());
      }
    });
    const jump = id => page.evaluate(id => {
      document.getElementById(id).scrollIntoView({behavior:'instant'});
    }, id);

    await step('goto index.html', () => page.goto(file('index.html')));
    await step('fonts ready', () => page.evaluate(() => document.fonts.ready));

    const menu = page.locator('#menu');
    const nav = page.locator('nav');
    const download = page.locator('.menu-download');
    await step('open mobile menu', async () => {
      await menu.tap();
      await nav.waitFor({state:'visible'});
      assert.equal(await menu.getAttribute('aria-expanded'), 'true');
      assert.ok((await download.boundingBox()).height >= 44);
    });
    await step('dismiss mobile menu by tap', async () => {
      await page.touchscreen.tap(200, 820);
      await nav.waitFor({state:'hidden'});
    });
    await step('open and close menu by keyboard', async () => {
      await menu.press('Enter');
      assert.ok(await page.evaluate(() => document.activeElement === document.querySelector('nav a')));
      await page.keyboard.press('Escape');
      assert.ok(await menu.evaluate(el => document.activeElement === el));
    });
    await step('navigate to #features via menu', async () => {
      await menu.tap();
      await page.locator('nav a[href="#features"]').tap();
      await nav.waitFor({state:'hidden'});
    });
    await step('wait for demo video playback', () =>
      page.waitForFunction(() => document.querySelector('video').currentTime > 0));
    // Playback starts as soon as the player intersects the window. Wait for
    // the link to reach its destination before resizing the story above it.
    await step('wait for #features scroll settle', () => page.waitForFunction(() => {
      const top = document.getElementById('features').getBoundingClientRect().top;
      return Math.abs(top - parseFloat(getComputedStyle(document.documentElement).scrollPaddingTop)) <= 1;
    }));

    for (const [width, height] of [[320,568],[844,390],[390,844],[730,1820],[1440,900]]) {
      await step('resize and cycle demos at ' + width + 'x' + height, async () => {
        await page.setViewportSize({width,height});
        await jump('features');
        assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
        await page.evaluate(() => {
          for (const button of document.querySelectorAll('[data-demo]')) button.click();
        });
        await page.waitForFunction(() => {
          const video = document.querySelector('video');
          return !video.paused && video.currentTime > 0 && !document.querySelector('.frame');
        });
        assert.equal(await page.locator('video').getAttribute('aria-describedby'), 'record-info');
      });
    }

    await step('pause video and switch to pin demo', async () => {
      await page.locator('.movie').click();
      await page.locator('[data-demo=pin]').click();
      await page.locator('.frame').waitFor({state:'detached'});
      assert.ok(await page.locator('video').evaluate(video => video.paused));
    });
    await step('check speed comparison idle clipboard metric', async () => {
      await page.setViewportSize({width:402,height:757});
      await jump('speed');
      // A phone browser can give checkboxes a fixed height even with appearance:none.
      await page.addStyleTag({content:':where(.settings input) {height:16px}'});
      const fitsSwitch = () => page.locator('.settings input').evaluate(input => {
        const thumb = getComputedStyle(input,'::before');
        const track = getComputedStyle(input);
        return input.offsetHeight === parseFloat(thumb.height) + parseFloat(track.paddingTop) + parseFloat(track.paddingBottom);
      });
      assert.ok(await fitsSwitch());
      await page.locator('.settings label').click();
      assert.ok(await fitsSwitch());
      await page.locator('.metric button:last-child').click();
      const idle = [comparison.copyIdleFacet,comparison.copyIdleSnip].map(ms => ms + ' ms');
      assert.deepEqual(await page.locator('.reading strong').allTextContents(), idle);
      await page.setViewportSize({width:1440,height:900});
      assert.ok(await fitsSwitch());
    });
    await step('check FAQ accordion', async () => {
      await jump('faq');
      await page.locator('summary').first().click();
      await page.locator('summary').nth(1).click();
      assert.equal(await page.locator('details[open]').count(), 1);
    });
    await step('open how-we-tested page and check tables', async () => {
      await page.locator('.resources a:first-child').click();
      await page.waitForSelector('.method table');
      assert.equal(await page.locator('[aria-labelledby=results-title] tbody tr').count(), 4);
      assert.equal(await page.locator('#accuracy tbody tr').count(), 3);
      assert.deepEqual(await page.locator('#accuracy td').allTextContents(),
        ['0.01%','1.2%','0.4%','14.7%','2.4%','64.6%']);
    });
    await step('resize how-we-tested to 320x568 and return to #get', async () => {
      await page.setViewportSize({width:320,height:568});
      assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
      await menu.tap();
      await download.tap();
      await page.waitForURL(/index\.html#get$/);
    });
    await step('check console and page errors', () => { assert.deepEqual(errors, []); });
  });

  test(engine.name() + ' plays the small demo until the full one can take over at the same moment', async t => {
    // Reduced motion keeps the demo paused, so its moment is exact.
    let page, closePage;
    const open = async options => {
      const opened = await openPage(t, pool, {...options, reducedMotion:'reduce'});
      page = opened.page;
      closePage = opened.close;
      page.setDefaultTimeout(15000);
      await page.addInitScript(() => {
        window.asked = [];
        const src = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'src');
        Object.defineProperty(HTMLMediaElement.prototype, 'src', {...src, set(url) {
          asked.push(url.replace(/.*\/|\.\w+$/g, ''));
          src.set.call(this, url);
        }});
        // WebKit can lose a seek made while the file is loading. Lose the first one every time.
        const time = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'currentTime'), lost = new WeakSet();
        Object.defineProperty(HTMLMediaElement.prototype, 'currentTime', {...time, set(value) {
          if (!this.classList.contains('next-size') || lost.has(this)) return time.set.call(this, value);
          lost.add(this);
        }});
      });
      await page.goto(file('index.html'));
    };
    await open({viewport:{width:390,height:844}, deviceScaleFactor:3});
    const shows = async (name, time, within = .15) => {
      try {
        await page.waitForFunction(([name, time, within]) => {
          const videos = document.querySelectorAll('video'), video = videos[0];
          return videos.length === 1 && new RegExp('/' + name + '\\.(mp4|webm)$').test(video.currentSrc) && video.paused
            && video.readyState >= 2 && !video.seeking && Math.abs(video.currentTime - time) < within
            && document.querySelector('.movie').getAttribute('aria-label') === 'Play demonstration'
            && !document.querySelector('.frame');
        }, [name, time, within]);
      } catch (err) {
        const diag = await page.evaluate(() => ({
          videos: [...document.querySelectorAll('video')].map(v => ({
            cls: v.className, src: v.currentSrc.split('/').pop(), paused: v.paused,
            readyState: v.readyState, seeking: v.seeking, currentTime: v.currentTime
          })),
          label: document.querySelector('.movie')?.getAttribute('aria-label'),
          frame: document.querySelectorAll('.frame').length
        })).catch(() => null);
        err.message += ' [expected ' + name + '@' + time + '+/-' + within + ', got ' + JSON.stringify(diag) + ']';
        throw err;
      }
    };
    const asked = () => page.evaluate(() => asked.splice(0));
    const at = time => page.evaluate(time => { document.querySelector('video').currentTime = time; }, time);
    await page.locator('.movie').click();
    await page.waitForFunction(() => document.querySelector('video').currentTime > .3);
    await page.locator('.movie').click();
    await at(2);
    await shows('zones-720', 2);
    // An upright phone has no more pixels for the enlarged player than the small file.
    await page.locator('.expand').click();
    await page.waitForTimeout(300);
    await shows('zones-720', 2);
    assert.deepEqual(await asked(), ['zones-720']);
    await closePage();

    // A laptop's enlarged player needs the full file. Closing keeps it. The next demo is small again.
    await open({viewport:{width:1440, height:900}});
    await page.locator('.movie').click();
    await page.waitForFunction(() => document.querySelector('video').currentTime > .3);
    await page.locator('.movie').click();
    await asked();
    await page.locator('[data-demo=pin]').click();
    await shows('pin-720', 0);
    await at(2);
    await shows('pin-720', 2);
    await page.locator('.expand').click();
    await shows('pin', 2);
    await page.locator('.expand').click();
    await shows('pin', 2);
    assert.deepEqual(await asked(), ['pin-720', 'pin']);

    // While the full file gets ready, the controls work on the one on screen.
    for (const [demo, action, time, name] of [['markup', 'seek', 8.2, 'markup'], ['record', 'replay', 0, 'record'], ['extractor', 'close', 3, 'extractor-720']]) {
      await page.locator('[data-demo=' + demo + ']').click();
      await shows(demo + '-720', 0);
      await at(3);
      await shows(demo + '-720', 3);
      const playing = await page.evaluate(action => {
        const first = document.querySelector('video'), click = name => document.querySelector(name).click();
        click('.expand');
        if (action === 'close') click('.expand');
        else if (action === 'replay') {
          click('.replay');
          click('.movie');
        } else {
          const seek = document.querySelector('.transport input');
          seek.value = 800;
          seek.dispatchEvent(new Event('input'));
        }
        return first === document.querySelector('video') && first.readyState > 0;
      }, action);
      assert.ok(playing, demo + ' stayed on screen');
      if (action === 'close') await page.waitForTimeout(300);
      // Replay runs for a moment before the pause.
      await shows(name, time, action === 'replay' ? 1.5 : .15);
      if (action !== 'close') await page.locator('.expand').click();
    }
  });

  test(engine.name() + ' keeps the demo moving while the full one gets ready', async t => {
    const {page} = await openPage(t, pool, {viewport:{width:1440,height:900}});
    page.setDefaultTimeout(15000);
    await keepLooping(page);
    await page.goto(file('index.html'));
    await page.evaluate(() => document.querySelector('#features').scrollIntoView({behavior:'instant'}));
    await page.waitForFunction(() => document.querySelector('video').currentTime > .2);
    await watchHandover(page);
    const seen = await page.evaluate(() => new Promise((resolve, reject) => {
      const old = document.querySelector('video'), labels = new Set();
      let blank = 0;
      document.querySelector('.expand').click();
      const began = performance.now();
      const look = () => {
        const video = document.querySelector('video');
        labels.add(document.querySelector('.movie').getAttribute('aria-label'));
        if (video.readyState < 2 || document.querySelector('.frame')) blank++;
        if (video !== old) return resolve({gap:window.handoverGap, blank, paused:video.paused, name:video.currentSrc.replace(/.*\/|\.\w+$/g, ''), labels:[...labels]});
        if (performance.now() - began > 12000) return reject(Error('no change'));
        requestAnimationFrame(look);
      };
      look();
    }));
    assert.ok(seen.gap < .1, 'gap ' + seen.gap);
    assert.deepEqual({...seen, gap:0}, {gap:0, blank:0, paused:false, name:'zones', labels:['Pause demonstration']});
  });

  test(engine.name() + ' abandons an HD upgrade that never gets metadata', async t => {
    const {page} = await openPage(t, pool, {viewport:{width:1440,height:900}});
    await page.addInitScript(() => {
      const proto = HTMLMediaElement.prototype;
      const src = Object.getOwnPropertyDescriptor(proto,'src');
      Object.defineProperty(proto,'src',{...src, set(url) {
        if (!this.classList.contains('next-size')) src.set.call(this,url);
      }});
    });
    await page.goto(file('index.html') + '#features');
    await page.waitForFunction(() => document.querySelector('video').currentTime > .1);
    await page.locator('.expand').click();
    await page.waitForFunction(() => document.querySelector('.next-size'));
    const start = await page.evaluate(() => {
      const now = performance.now.bind(performance);
      performance.now = () => now() + 60000;
      return document.querySelector('video').currentTime;
    });
    await page.waitForFunction(start => {
      const v = document.querySelector('video');
      return !document.querySelector('.next-size') && !v.paused && v.currentTime !== start && v.currentSrc.includes('zones-720.');
    },start,{timeout:4000});
  });

  test(engine.name() + ' changes to the full demo on a slow player, and plays on alone if that never starts', async t => {
    // A slow player, like WebKit on Linux: the hidden video takes `delay` ms to start, and
    // again after each change of speed. Without a delay it never starts.
    const open = async (demo, delay) => {
      const {page} = await openPage(t, pool, {viewport:{width:1440,height:900}});
      page.setDefaultTimeout(18000);
      await keepLooping(page);
      await page.addInitScript(delay => {
        const media = HTMLMediaElement.prototype, {play, pause} = media, starting = new WeakMap();
        const stop = video => {
          clearTimeout(starting.get(video));
          starting.delete(video);
        };
        const start = video => {
          stop(video);
          if (delay) starting.set(video, setTimeout(() => { stop(video); play.call(video).catch(() => {}); }, delay));
        };
        media.play = function () {
          if (!this.classList.contains('next-size')) return play.call(this);
          if (this.paused && !starting.has(this)) start(this);
          return Promise.resolve();
        };
        media.pause = function () {
          stop(this);
          return pause.call(this);
        };
        const rate = Object.getOwnPropertyDescriptor(media, 'playbackRate');
        Object.defineProperty(media, 'playbackRate', {...rate, set(value) {
          if (value === this.playbackRate) return;
          rate.set.call(this, value);
          if (this.paused && !starting.has(this)) return;
          pause.call(this);
          start(this);
        }});
      }, delay);
      await page.goto(file('index.html'));
      await page.locator('[data-demo=' + demo + ']').click();
      await page.waitForFunction(() => document.querySelector('video').currentTime > .2);
      if (delay) await watchHandover(page);
      await page.locator('.expand').click();
      await page.waitForFunction(() => document.querySelector('.next-size'));
      await page.waitForFunction(() => !document.querySelector('.next-size'));
      if (delay) {
        const gap = await page.evaluate(() => window.handoverGap);
        assert.ok(gap < .1, 'slow player gap ' + gap);
      }
      const from = await page.evaluate(() => document.querySelector('video').currentTime);
      await page.waitForFunction(from => document.querySelector('video').currentTime !== from, from);
      return page.evaluate(() => {
        const video = document.querySelector('video');
        return [video.currentSrc.replace(/.*\/|\.\w+$/g, ''), video.paused, document.querySelector('.movie').getAttribute('aria-label')];
      });
    };
    const [late, never] = await Promise.all([open('zones', 150), open('extractor', 0)]);
    assert.deepEqual(late, ['zones', false, 'Pause demonstration']);
    assert.deepEqual(never, ['extractor-720', false, 'Pause demonstration']);
  });

  test(engine.name() + ' plays on when the full demo fails, and waits for Play when both do', async t => {
    // Inline this window needs the small file, enlarged the full one, and a wider window the full one inline.
    const {page} = await openPage(t, pool, {viewport:{width:1440,height:900}, deviceScaleFactor:1.4});
    page.setDefaultTimeout(10000);
    await keepLooping(page);
    // Files whose name matches `broken` are missing. `asked` lists every file the player opens.
    await page.addInitScript(() => {
      window.broken = /\/zones\./;
      window.asked = [];
      const src = Object.getOwnPropertyDescriptor(HTMLMediaElement.prototype, 'src');
      Object.defineProperty(HTMLMediaElement.prototype, 'src', {...src, set(url) {
        asked.push(url.replace(/.*\/|\.\w+$/g, ''));
        src.set.call(this, broken.test(url) ? 'media/missing.mp4' : url);
      }});
    });
    await page.goto(file('index.html'));
    const breakFiles = pattern => page.evaluate(pattern => { broken = new RegExp(pattern); asked.length = 0; }, pattern);
    const asked = () => page.evaluate(() => asked.splice(0));
    const plays = (name, from) => page.waitForFunction(([name, from]) => {
      const video = document.querySelector('video');
      return video.currentSrc.includes('/' + name + '.') && !video.paused && video.currentTime > from && !document.querySelector('.frame');
    }, [name, from]);
    await page.evaluate(() => document.querySelector('#features').scrollIntoView({behavior:'instant'}));
    await plays('zones-720', 1);
    await page.locator('.expand').click();
    await page.waitForFunction(() => asked.length === 2 && !document.querySelector('.next-size'));
    await plays('zones-720', 1);
    assert.deepEqual(await asked(), ['zones-720', 'zones']);
    // Enlarging again asks for the full file once more.
    await page.locator('.expand').click();
    await breakFiles('never');
    await page.evaluate(() => { document.querySelector('video').currentTime = 0; });
    await page.locator('.expand').click();
    await plays('zones', 1);

    // In a large window, both files of the next demo are missing.
    await page.locator('.expand').click();
    await page.setViewportSize({width:1920, height:900});
    await breakFiles('pin');
    await page.locator('[data-demo=pin]').click();
    await page.waitForFunction(() => asked.length === 2 && !document.querySelector('video').dataset.loaded && !document.querySelector('.frame'));
    assert.deepEqual(await asked(), ['pin', 'pin-720']);
    for (const width of [1910, 1900]) {
      await page.setViewportSize({width, height:900});
      await page.waitForTimeout(100);
    }
    assert.deepEqual(await asked(), []);
    assert.deepEqual(await page.evaluate(() => [document.querySelector('.movie').getAttribute('aria-label'),
      document.querySelector('.time').textContent, document.querySelector('.transport input').value]), ['Play demonstration', '', '0']);
    await breakFiles('never');
    await page.locator('.movie').click();
    await plays('pin', .2);
    assert.deepEqual(await asked(), ['pin']);
  });

  test(engine.name() + ' frames the selected lines without moving the heading or joining table cells', async t => {
    const {page} = await openPage(t, pool, {reducedMotion:'reduce'});
    for (const [name, selector] of [['index.html','h1'], ['how-we-tested.html','[aria-labelledby=results-title] table']]) {
      await page.goto(file(name));
      await page.evaluate(() => document.fonts.ready);
      const target = page.locator(selector);
      const before = await target.boundingBox();
      await target.evaluate(el => getSelection().selectAllChildren(el));
      await page.waitForSelector('.selection span');
      assert.deepEqual(await target.boundingBox(), before);
      for (const width of [390,1440,2560]) {
        await page.setViewportSize({width, height:900});
        for (const colorScheme of ['light','dark']) {
          await page.emulateMedia({colorScheme});
          const result = await target.evaluate(async el => {
            await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
            const layer = document.querySelector('.selection');
            const boxes = [...layer.children].map(mark => mark.getBoundingClientRect());
            const overlap = boxes.some((a,i) => boxes.slice(i+1).some(b =>
              a.right > b.left && b.right > a.left && a.bottom > b.top && b.bottom > a.top));
            const range = document.createRange();
            range.selectNodeContents(el);
            const text = [...range.getClientRects()].filter(r => r.width && r.height);
            const aligned = boxes.every(b => text.some(r => Math.abs(r.left - b.left) <= 14.1
              && Math.abs(r.top + r.height / 2 - b.top - b.height / 2) < 2));
            return {count:boxes.length, overlap, aligned, animations:layer.getAnimations({subtree:true}).length,
              blend:getComputedStyle(layer.firstChild).mixBlendMode};
          });
          // The four row labels put their second half on a line of its own on phones.
          assert.deepEqual(result, {count:selector === 'h1' ? 2 : width === 390 ? 20 : 16,
            overlap:false, aligned:true, animations:0, blend:colorScheme === 'light' ? 'multiply' : 'screen'});
        }
      }
      await target.evaluate(el => {
        el.setAttribute('data-own-selection', '');
        getSelection().removeAllRanges();
        getSelection().selectAllChildren(el);
      });
      await page.waitForSelector('.selection', {state:'detached'});
      assert.ok(await page.evaluate(() => !getSelection().isCollapsed && !document.documentElement.classList.contains('framed')));
    }
  });

  test(engine.name() + ' keeps the slip selection separate from nearby page text', async t => {
    const {page} = await openPage(t, pool, {viewport:{width:1440,height:900},reducedMotion:'reduce'});
    await page.goto(file('index.html'));
    await page.evaluate(() => document.fonts.ready);
    await steadyExample(page, '#text', async check => {
      const phrase = page.locator('#text .about strong');
      const slip = page.locator('#text .extract');
      assert.equal(await slip.getAttribute('data-own-selection'),'');
      const output = page.locator('#text output');
      const box = await slip.boundingBox();
      const drag = async (x,y,right) => {
        await page.mouse.move(x,y);
        await page.mouse.down();
        await page.mouse.move(right,y,{steps:10});
        await page.mouse.up();
      };
      const selectPhrase = async () => {
        const words = await phrase.boundingBox();
        await drag(words.x+1,words.y+words.height/2,words.x+words.width-1);
        await page.waitForSelector('.selection span');
        assert.equal(await page.evaluate(() => getSelection().toString().trim()),'PP-OCRv6');
        await check();
      };
      const before = await output.textContent();
      await selectPhrase();
      assert.equal(await output.textContent(),before);
      await drag(box.x+.37*box.width,box.y+.65*box.height,box.x+.47*box.width);
      assert.equal(await output.textContent(),'739 418');
      const overlap = await page.evaluate(() => {
        const slip = document.querySelector('.extract').getBoundingClientRect();
        return [...document.querySelectorAll('.selection span')].some(span => {
          const mark = span.getBoundingClientRect();
          return mark.left < slip.right && mark.right > slip.left && mark.top < slip.bottom && mark.bottom > slip.top;
        });
      });
      assert.equal(overlap,false);
      await selectPhrase();
      assert.equal(await output.textContent(),'739 418');
      await page.locator('#text .select-all').click();
      const pills = await slip.locator('.picked span').evaluateAll(rows => rows.map(row => {
        const box = row.parentElement.getBoundingClientRect();
        const {x,y,bottom,height} = row.getBoundingClientRect();
        const radius = parseFloat(getComputedStyle(row).borderTopLeftRadius);
        return {x,y:(y-box.y)*520/box.height,bottom:(bottom-box.y)*520/box.height,
          rounded:Math.abs(radius - Math.min(7,height*.25)) < .1};
      }));
      assert.equal(pills.length,5);
      assert.ok(pills.every((p,i) => p.rounded && p.x === pills[0].x && (!i || pills[i-1].bottom < p.y)));
      // The slip has two horizontal rules, each two pixels high.
      assert.ok(pills[1].bottom < 204 && pills[2].y > 206);
      assert.ok(pills[3].bottom < 393 && pills[4].y > 395);
    });
  });

  test(engine.name() + ' a third click opens the paragraph from the exact selected word', async t => {
    const {page} = await openPage(t, pool, {viewport:{width:1440,height:900}});
    await page.goto(file('how-we-tested.html'));
    await page.evaluate(() => getSelection().selectAllChildren(document.querySelector('h1')));
    await page.waitForSelector('.selection span');
    await page.evaluate(() => getSelection().removeAllRanges());
    await page.waitForSelector('.selection', {state:'detached'});
    const word = await page.locator('.lead').evaluate(el => {
      const range = document.createRange(), start = el.firstChild.data.indexOf('Snipping');
      range.setStart(el.firstChild, start);
      range.setEnd(el.firstChild, start + 'Snipping'.length);
      const {left,right,top,bottom} = range.getBoundingClientRect();
      // Inspect the first frame even if the host is busy.
      const animate = Element.prototype.animate;
      Element.prototype.animate = function (...args) {
        const animation = animate.apply(this, args);
        if (this.closest('.selection')) { animation.pause(); animation.currentTime = 0; }
        return animation;
      };
      return {left,right,x:(left+right)/2,y:(top+bottom)/2};
    });
    await page.mouse.move(word.x, word.y);
    const press = async clickCount => {
      await page.mouse.down({clickCount});
      await page.mouse.up({clickCount});
    };
    for (const late of [false,true]) {
      await press(1);
      await press(2);
      await page.waitForSelector('.selection span', {state:'attached'});
      const band = page.locator('.selection span').first();
      await band.evaluate(el => el.getAnimations().forEach(a => a.finish()));
      const box = await band.boundingBox();
      const radius = () => band.evaluate(el => parseFloat(getComputedStyle(el).borderTopLeftRadius));
      assert.ok(Math.abs(await radius() - Math.min(7,box.height*.25)) < .1);
      const pad = word.left - box.x;
      assert.ok(pad > 4 && pad < 15 && Math.abs(box.x + box.width - word.right - pad) < 1);
      if (late) {
        // A resize can paint the new range before the browser delivers selectionchange.
        await page.evaluate(() => document.addEventListener('selectionchange', event => {
          event.stopImmediatePropagation();
        }, {capture:true,once:true}));
      }
      await press(3);
      if (late) await page.evaluate(() => dispatchEvent(new Event('resize')));
      await page.waitForSelector('.selection span + span', {state:'attached'});
      if (late) await page.evaluate(() => document.dispatchEvent(new Event('selectionchange')));
      const from = await band.boundingBox();
      assert.ok(Math.abs(from.x - box.x) < 1 && Math.abs(from.width - box.width) < 1);
      await band.evaluate(el => el.getAnimations().forEach(a => a.finish()));
      const expanded = await band.boundingBox();
      assert.ok(expanded.width > box.width + 100);
      assert.ok(Math.abs(await radius() - Math.min(7,expanded.height*.25)) < .1);
      await page.evaluate(() => getSelection().removeAllRanges());
      await page.waitForSelector('.selection', {state:'detached'});
    }
  });

  test(engine.name() + ' keeps the download section steady on desktop and snug against the FAQ on phones', async t => {
    const {page} = await openPage(t, pool, {reducedMotion:'reduce'});
    await page.goto(file('index.html') + '#faq');
    await page.evaluate(() => document.fonts.ready);
    for (const [width, height] of [[2000,980], [390,844], [320,568]]) {
      await page.setViewportSize({width, height});
      const gap = await page.evaluate(async () => {
        const paint = () => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
        const questions = [...document.querySelectorAll('.questions summary')];
        const last = questions.at(-1);
        const top = () => document.querySelector('#get').getBoundingClientRect().top;
        const faq = document.querySelector('#faq');
        const compact = matchMedia('(max-width:900px)').matches;
        const padding = parseFloat(getComputedStyle(faq).paddingTop);
        const spare = () => compact ? Math.abs(top() - last.parentElement.getBoundingClientRect().bottom - padding) : 0;
        await paint();
        last.scrollIntoView({block:'center', behavior:'instant'});
        await paint();
        const start = top(), offset = scrollY;
        let movement = spare();
        for (const question of [last, ...questions, last]) {
          question.click();
          await paint();
          // On phones only the open paragraph should move the download section.
          const answer = compact && faq.querySelector('details[open] p');
          const expected = start + (answer ? answer.getBoundingClientRect().height : 0);
          movement = Math.max(movement, spare(), Math.abs(top() - expected), Math.abs(top() + scrollY - expected - offset));
        }
        return movement;
      });
      assert.ok(gap <= 1, 'download section moved ' + gap + 'px at ' + width + 'px');
    }
  });

  test(engine.name() + ' animates FAQ answers in both directions on phones', async t => {
    const {page} = await openPage(t, pool, {viewport:{width:402,height:674},hasTouch:true});
    await page.goto(file('index.html') + '#faq');
    await page.evaluate(() => document.fonts.ready);
    const heights = await page.evaluate(async () => {
      const item = document.querySelector('details:last-of-type');
      const summary = item.querySelector('summary');
      const height = () => item.getBoundingClientRect().height;
      summary.scrollIntoView({block:'center',behavior:'instant'});
      const closed = height(), samples = [];
      for (const open of [true,false]) {
        item.open = open;
        // getAnimations() can report only the plus sign, which finishes first.
        const start = await new Promise(requestAnimationFrame);
        const frames = [];
        do {
          frames.push(height());
        } while (await new Promise(requestAnimationFrame) - start < 500);
        frames.push(height());
        samples.push(frames);
      }
      return {closed,opening:samples[0],closing:samples[1]};
    });
    const {closed,opening,closing} = heights;
    const open = opening.at(-1);
    const between = h => closed < h && h < open;
    assert.ok(opening.some(between) && closing.some(between), 'FAQ heights ' + JSON.stringify(heights));
    assert.equal(closing.at(-1),closed);
  });

  test(engine.name() + ' skips links in a closing FAQ answer', async t => {
    const {page} = await openPage(t, pool, {viewport:{width:402,height:674}});
    await page.goto(file('index.html') + '#faq');
    const focusable = await page.evaluate(async () => {
      const item = document.querySelector('details:last-of-type');
      const link = item.querySelector('a');
      const summary = item.querySelector('summary');
      const results = [];
      for (const open of [true,false,true]) {
        summary.focus({preventScroll:true});
        item.open = open;
        await new Promise(requestAnimationFrame);
        link.focus({preventScroll:true});
        results.push(document.activeElement === link);
      }
      return results;
    });
    assert.deepEqual(focusable,[true,false,true]);
    const question = page.locator('details').nth(7);
    await question.evaluate(el => el.open = true);
    await page.waitForFunction(() => document.querySelectorAll('details')[7].offsetHeight > 90);
    await question.evaluate(el => el.open = false);
    await page.waitForFunction(() => !document.querySelectorAll('details')[7].querySelector('p').inert);
    if (engine === chromium || engine === webkit) {
      assert.ok(await page.evaluate(() => window.find('pins and unsaved edits',false,false,true)));
    }
  });

  test(engine.name() + ' releases the closed answer when hover changes during the fold', async t => {
    const {page} = await openPage(t, pool, {viewport:{width:1440,height:900}});
    await page.goto(file('index.html') + '#faq');
    const question = page.locator('details').nth(7);
    const summary = question.locator('summary');
    await summary.evaluate(el => el.scrollIntoView({block:'center',behavior:'instant'}));
    await summary.click();
    await page.waitForTimeout(420);
    await summary.click();
    await page.waitForTimeout(200);
    await page.mouse.move(10,300);
    await page.waitForFunction(() => !document.querySelectorAll('details')[7].querySelector('p').inert,null,{timeout:2000});
    assert.equal(await question.evaluate(el => el.open),false);
  });

  test(engine.name() + ' keeps Shift+Tab focus clear of the fixed header with reduced motion', async t => {
    const {page} = await openPage(t, pool, {viewport:{width:1280,height:800}, reducedMotion:'reduce'});
    for (const [width, height] of [[1280,800],[320,568],[640,400]]) {
      await page.setViewportSize({width, height});
      await page.goto(file('index.html'));
      await page.evaluate(() => document.fonts.ready);
      await page.locator('.back').focus();
      for (let i = 0; i < 45; i++) {
        await page.keyboard.press('Shift+Tab');
        await page.waitForTimeout(40);
        const state = await page.evaluate(() => {
          const el = document.activeElement;
          const header = document.querySelector('header');
          if (!el || header.contains(el) || el.classList.contains('skip') || el === document.body) return {done:true};
          const box = el.getBoundingClientRect();
          const nav = header.getBoundingClientRect();
          return {done:false, tag:el.tagName + '.' + el.className, top:box.top, bottom:box.bottom, height:box.height, navBottom:nav.bottom, viewHeight:innerHeight};
        });
        if (state.done) break;
        assert.ok(state.top >= state.navBottom - 0.5,
          `${engine.name()} ${width}x${height} ${state.tag} top ${state.top} under header ${state.navBottom}`);
        if (state.height <= state.viewHeight - state.navBottom) {
          assert.ok(state.bottom <= state.viewHeight + 0.5,
            `${engine.name()} ${width}x${height} ${state.tag} bottom ${state.bottom} past viewport ${state.viewHeight}`);
        }
      }
    }
  });

  // Dedicated browser instance: WEBGL_lose_context resets the GPU context intentionally.
  test(engine.name() + ' releases the decoded 3D pictures and draws them again after losing the GPU', async t => {
    const browser = await engine.launch(fullChromium);
    t.after(() => closeBrowser(browser));
    const page = await browser.newPage({viewport:{width:1000,height:700}});
    await page.addInitScript(() => {
      window.bitmaps = [];
      const decode = createImageBitmap;
      window.createImageBitmap = async (...args) => {
        const bitmap = await decode(...args);
        bitmaps.push(bitmap);
        return bitmap;
      };
    });
    await page.goto(file('index.html'));
    if (!await hasWebGL2(page)) return t.skip('no WebGL');
    await page.evaluate(() => document.getElementById('select').scrollIntoView({behavior:'instant'}));
    // The scene is on screen, and every bitmap it decoded is closed. A closed one has no width.
    const drawn = count => page.waitForFunction(count => document.querySelector('.visual.ready') && document.querySelector('.stage a[aria-current]').hash === '#select'
      && bitmaps.length === count && bitmaps.every(bitmap => bitmap.width === 0), count);
    // Read the canvas right after a new drawing, in the same frame.
    const picture = () => page.evaluate(() => new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('3D canvas picture readback timed out waiting for animation frame')), 15000);
      dispatchEvent(new Event('resize'));
      requestAnimationFrame(() => {
        clearTimeout(timer);
        const copy = document.createElement('canvas');
        copy.width = copy.height = 64;
        const ctx = copy.getContext('2d', {willReadFrequently:true});
        ctx.drawImage(document.querySelector('.visual canvas'), 0, 0, 64, 64);
        resolve([...ctx.getImageData(0, 0, 64, 64).data]);
      });
    }));
    await drawn(2);
    const before = await picture();
    await page.evaluate(() => {
      window.gpu = document.querySelector('.visual canvas').getContext('webgl2').getExtension('WEBGL_lose_context');
      gpu.loseContext();
    });
    await page.locator('.visual:not(.ready)').waitFor({state:'attached'});
    await page.evaluate(() => gpu.restoreContext());
    await drawn(4);
    const after = await picture();
    const greens = before.filter((_, i) => i % 4 === 1 && before[i + 2] === 255);
    assert.ok(Math.max(...greens) - Math.min(...greens) > 100, 'the picture is not empty');
    assert.ok(before.every((value, i) => Math.abs(value - after[i]) <= 3), 'the same picture comes back');
  });
}

describe('site', {concurrency: false}, () => {
  if (wantUnit) {
    describe('unit', {concurrency: false}, () => {
      test('changing the release updates the download without relabeling historical results', () => {
        for (const version of ['0.1.9','1.10.100','23.45.67']) {
          const pages = render(readme, release(version));
          const home = pages['index.html'];
          const url = 'https://github.com/candygoogy/facet/releases/download/v' + version + '/facet-setup-' + version + '.exe';
          assert.equal(home.split(url).length - 1, 3);
          assert.ok(home.includes('v' + version + ' · 7.50 MiB'));
          assert.ok(home.includes('/releases/tag/v' + version + '"'));
          assert.ok(home.includes('"softwareVersion": "' + version + '"'));
          assert.ok(pages['how-we-tested.html'].includes('/tree/v' + comparison.tested + '"'));
        }
      });

      test('drafts, missing assets and malformed benchmarks fail the build', () => {
        const valid = release('1.0.0');
        for (const change of [{draft:true},{prerelease:true},{assets:[]},{tag_name:'v1.0.1'},{tag_name:'nightly'}]) {
          assert.throws(() => releaseData(readme, {...valid,...change}));
        }
        for (const change of [{size:0},{size:-1},{size:1.5},{state:'new'}]) {
          const assets = [{...valid.assets[0], ...change}];
          assert.throws(() => releaseData(readme, {...valid, assets}));
        }
        assert.throws(() => benchmarkData(readme.replace('→ capture screen visible', '→ unknown')));
        assert.throws(() => benchmarkData(readme.replace('→ image on clipboard', '→ unknown')));
        assert.throws(() => benchmarkData(readme.replace('4K, 240 Hz, idle PC', '4K, 144 Hz, idle PC')));
      });

      test('new measurements reach both pages and the chart scale still fits', () => {
        for (const ms of [0.1,8,33.2,400,1170]) {
          const updated = readme.replace(/(→ capture screen visible\*\* \(warm, [0-9]+ presses\) \| \*\*)[\d.]+ ms/, (_, prefix) => prefix + ms + ' ms');
          const result = render(updated, release('1.2.3'));
          assert.ok(result['index.html'].includes('<strong>' + ms + ' ms</strong> with Facet'));
          assert.ok(result['how-we-tested.html'].includes('Capture <span>Back-to-back</span></th><td>' + ms + ' ms</td>'));
          const [opening] = JSON.parse(benchmarkData(updated).timings);
          assert.equal(opening.values[0][0], ms);
          assert.ok(opening.limit >= ms);
        }
      });

      test('both pages are discoverable and their local links resolve', () => {
        assert.ok(read('robots.txt').includes('Sitemap: ' + origin + 'sitemap.xml'));
        const urls = Array.from(read('sitemap.xml').matchAll(/<loc>(.*?)<\/loc>/g), m => m[1]);
        assert.deepEqual(urls, [...pages.values()]);
        for (const [name, canonical] of pages) {
          const html = read(name);
          assert.ok(html.includes('rel="canonical" href="' + canonical + '"'));
          const ids = Array.from(html.matchAll(/\bid="([^"]+)"/g), m => m[1]);
          assert.equal(ids.length, new Set(ids).size);
          // The inlined stylesheet has attribute selectors such as a[href="#get"]. They are not links.
          for (const [, ref] of html.replace(/<style>[\s\S]*?<\/style>/, '').matchAll(/(?:src|href|poster)="([^"]+)"/g)) {
            if (ref.startsWith('https://')) continue;
            const [path, id] = ref.split('#');
            if (path) assert.ok(statSync(join(root, path)).isFile(), path);
            if (id) assert.ok(read(path || name).includes('id="' + id + '"'), ref);
          }
          const meta = JSON.parse(html.match(/<script type="application\/ld\+json">([^<]+)<\/script>/)[1]);
          assert.equal(meta.url, canonical);
          assert.equal(new URL(meta.image).origin, new URL(origin).origin);
          assert.ok(statSync(join(root, new URL(meta.image).pathname)).size > 0);
          for (const tag of ['og:image', 'twitter:image']) {
            assert.ok(html.includes('="' + tag + '" content="' + meta.image + '"'));
          }
          if (name === 'index.html') {
            assert.equal(meta['@type'], 'SoftwareApplication');
            assert.ok(html.includes('href="' + meta.downloadUrl + '"'));
            assert.ok(meta.downloadUrl.includes('/v' + meta.softwareVersion + '/'));
          }
        }
      });

      test('the first view stays light and every demo has both video formats', () => {
        const size = path => statSync(join(root, path)).size;
        const fingerprinted = Array.from(read('index.html').matchAll(/["(](assets\/[^")]+)/g), m => m[1]);
        const initial = ['index.html', ...new Set(fingerprinted), 'media/shortcut.webp','media/zones.webp'];
        assert.ok(initial.some(path => path.endsWith('.woff2')) && initial.filter(path => path.endsWith('.js')).length === 3);
        assert.ok(initial.reduce((n, path) => n + size(path), 0) < 400 * 1024);
        // motion.js loads the 3D by the names the build gave it.
        const motion = read(fingerprinted.find(path => path.startsWith('assets/motion.')));
        const [three, hardware] = Array.from(motion.matchAll(/script\('(assets\/(?:three|hardware)\.[0-9a-f]{10}\.js)'\)/g), m => m[1]);
        // The mesh codec in motion.js keeps the 3D download near 1.4 MB. Repacking it
        // in the old delta format would more than double it.
        assert.ok(size(hardware) < 1.45 * 1024 * 1024);
        // three.js is built without the shader chunks ShaderMaterial never uses.
        assert.ok(size(three) < 450 * 1024);
        const demos = Array.from(read('index.html').matchAll(/data-demo="(\w+)"/g), m => m[1]);
        assert.equal(demos.length, 5);
        for (const name of demos) {
          for (const ext of ['mp4','webm']) {
            const small = size('media/' + name + '-720.' + ext);
            assert.ok(small > 50_000 && small < size('media/' + name + '.' + ext) / 2, name + '-720.' + ext);
          }
          // The H.264 level a decoder needs, from the avcC box. Older phones stop at 4.2.
          const level = path => { const bytes = readFileSync(join(root, path)); return bytes[bytes.indexOf('avcC') + 7]; };
          assert.ok(level('media/' + name + '-720.mp4') <= 32 && level('media/' + name + '.mp4') <= 42, name + ' level');
          for (const ext of ['webp','mp4','webm']) {
            const bytes = size('media/' + name + '.' + ext);
            assert.ok(bytes > 0 && bytes < 2 * 1024 * 1024, name + '.' + ext);
          }
        }
      });

      test('the subset font covers every character the pages and scripts show', () => {
        const font = fontCharacters(join(root, 'assets', readdirSync(join(root, 'assets')).find(name => name.endsWith('.woff2'))));
        assert.ok(font.size > 95 && font.size < 240, 'font characters ' + font.size);
        // A browser can translate the pages. Without these letters it mixes a second font into words.
        assert.deepEqual([...'ÄÖÜäöüßÀÂÇÈÉÊËÎÏÔÙÛàâçèéêëîïôùûÿŒœÁÍÑÓÚáíñóú¿¡ÃÕãõÅÆØåæøªº'].filter(ch => !font.has(ch.codePointAt(0))), []);
        const scripts = readdirSync(join(root, 'assets')).filter(name => name.endsWith('.js')).map(name => read('assets/' + name));
        const pages = ['index.html', 'how-we-tested.html'].map(name => read(name)
          .replace(/<(script|style|svg)\b[\s\S]*?<\/\1>/g, '').replace(/<[^>]+>/g, '')
          .replace(/&#x([\da-f]+);/gi, (_, code) => String.fromCodePoint(parseInt(code, 16)))
          .replace(/&#(\d+);/g, (_, code) => String.fromCodePoint(code))
          .replace(/&(\w+);/g, (entity, name) => {
            const known = {nbsp:'\u00a0', amp:'&', lt:'<', gt:'>', quot:'"', apos:"'", middot:'\u00b7', rarr:'\u2192', copy:'\u00a9'};
            assert.ok(name in known, 'Add ' + entity + ' to this test');
            return known[name];
          }));
        const missing = new Set([...[...pages, ...scripts].join('')].filter(ch => !/[ \r\n\t]/.test(ch) && !font.has(ch.codePointAt(0))));
        // The font has ASCII, Latin-1 letters, punctuation and symbols. For other letters, subset the Manrope
        // variable font again (pyftsubset --flavor=woff2 --layout-features='*') with them included.
        assert.deepEqual([...missing], []);
      });

      test('the packed 3D model decodes to the same triangles', async () => {
        const source = readFileSync(join(__dirname, '..', 'public', 'motion.js'), 'utf8').replaceAll('\r\n', '\n');
        const decoder = source.slice(source.indexOf('  function decode64('), source.indexOf('  }\n', source.indexOf('    return parts;\n')) + 4);
        const window = {DecompressionStream};
        new Function('window', readFileSync(join(__dirname, '..', 'public', 'media', 'hardware.js'), 'utf8'))(window);
        const digest = createHash('sha256');
        class Store { constructor(array) { this.array = array; } }
        const T = {BufferAttribute:Store, InterleavedBuffer:Store, InterleavedBufferAttribute:Store,
          BufferGeometry:class { setAttribute(name, {array}) { if (ArrayBuffer.isView(array)) digest.update(array); else digest.update(array.array); }
            setIndex({array}) { digest.update(array); } }};
        const parts = await new Function('window', decoder + '\n  return unpack;')(window)(window.facetHardware, T);
        assert.equal(Object.keys(parts).length, 11);
        // All 250,337 triangles of this model were compared with the uncompressed original on 2026-12-22.
        assert.equal(digest.digest('hex'), '367e2aaedb167555cd1624579cdf9612bf7f78be11a14d8a28463277889fdaa1');
      });

      test('the packed terrain decodes to the same heights', async () => {
        const source = readFileSync(join(__dirname, '..', 'public', 'motion.js'), 'utf8').replaceAll('\r\n', '\n');
        const part = (from, to) => source.slice(source.indexOf(from), source.indexOf(to));
        const window = {DecompressionStream};
        new Function('window', readFileSync(join(__dirname, '..', 'public', 'media', 'hardware.js'), 'utf8'))(window);
        let positions;
        class Stub { add() {} }
        const T = {Scene:Stub, PerspectiveCamera:Stub, ShaderMaterial:Stub, WebGLRenderTarget:Stub, Mesh:Stub,
          PlaneGeometry:class {
            constructor(width, height, columns, rows) {
              positions = new Float32Array(3 * (columns + 1) * (rows + 1));
              this.attributes = {position:{array:positions}};
            }
            deleteAttribute() {}
          }};
        await new Function('window', 'T', part('  function decode64(', '  // Building the scene takes') + part('  function makeTerrain(', '  async function createScene(')
          + '\n  return inflate(window.facetRelief).then(data => makeTerrain(T, null, null, data));')(window, T);
        assert.equal(positions.length, 3 * 321 * 321);
        // The digest is of the heights the uncompressed-delta decoder before 2026-12-22 gave for the same terrain.
        const heights = positions.filter((_, i) => i % 3 === 2);
        assert.equal(createHash('sha256').update(heights).digest('hex'), '3a2d7ebc0bd195bee41810e006f5b5337399bef7d6c1497a5e8de5e9d62e7d5c');
      });
    });
  }

  if (wantBrowser('chromium')) {
    describe('chromium', {concurrency: false}, () => {
      const pool = createBrowserPool(chromium, {channel:'chromium'});
      after(() => pool.closeAll());

      test('intro steps stay put and clear of the next link when jumping by keyboard', async t => {
        const {page} = await openPage(t, pool);
        await page.addInitScript(() => { HTMLCanvasElement.prototype.getContext = () => null; });
        for (const [width,height] of [[320,568],[390,844],[1440,900]]) {
          await page.setViewportSize({width,height});
          await page.goto(file('index.html'));
          await page.evaluate(() => document.fonts.ready);
          const links = page.locator('.steps a');
          await links.first().waitFor();
          const positions = () => links.evaluateAll(links => {
            const next = document.querySelector('.next').getBoundingClientRect();
            const current = links.find(link => link.hasAttribute('aria-current'));
            const name = getComputedStyle(current,'::before');
            const targets = links.map((link,i) => {
              const {x,y,width,height} = link.getBoundingClientRect();
              if (x < next.right || x + width > innerWidth || width < 24 || height < 44) throw Error('step target');
              if (link.ariaLabel !== (i+1) + '. ' + link.dataset.name) throw Error('step name');
              return [x,y,width,height];
            });
            return {targets,name:[name.left,name.top,name.width,name.height]};
          });
          const start = await positions();
          assert.equal(start.targets.length,6);
          // The first number has its line before anything moves.
          const first = await page.evaluate(() => {
            const {width,height} = document.querySelector('.step-line path').getBBox();
            return [width + 2,height + 2,document.querySelector('.steps span').offsetWidth];
          });
          assert.ok(first.every(size => Math.abs(size - first[2]) < 1),'first line ' + first);
          await links.first().focus();
          await page.keyboard.press('Tab');
          await page.waitForFunction(() => {
            const link = document.querySelector('.steps a:focus-visible');
            return link?.hash === '#capture' && getComputedStyle(link,'::after').opacity === '1';
          });
          for (const hash of ['#copied','#desk','#top']) {
            const link = page.locator('.steps [href="' + hash + '"]');
            // A fractional anchor can be within a pixel one frame before
            // Chromium finishes scrolling and accepts the next jump.
            await page.evaluate(() => {
              window.stepEnded = false;
              document.addEventListener('scrollend', () => { window.stepEnded = true; }, {once:true});
            });
            await link.press('Enter');
            await page.waitForFunction(hash => {
              const current = document.querySelectorAll('.steps [aria-current=step]');
              return window.stepEnded && current.length === 1 && current[0].hash === hash &&
                Math.abs(document.querySelector(hash).getBoundingClientRect().top) < 1;
            },hash);
            assert.deepEqual(await positions(),start);
          }
          // The line leaves the old number, forwards and back, and closes round the new one.
          for (const hash of ['#capture','#press','#capture','#copied']) {
            const {from,ends} = await page.evaluate(async hash => {
              const area = document.querySelector('.steps'), line = area.querySelector('.step-line path');
              const settle = () => area.getAnimations({subtree:true}).forEach(a => a.finish());
              const middle = link => {
                const {left,bottom,width} = link.firstElementChild.getBoundingClientRect(), {left:x,top:y} = area.getBoundingClientRect();
                return [left - x + width/2,bottom - y - 1];
              };
              const at = length => { const {x,y} = line.getPointAtLength(length); return [x,y]; };
              const apart = (a,b) => Math.hypot(a[0]-b[0],a[1]-b[1]);
              settle();
              const old = middle(area.querySelector('[aria-current]'));
              scrollTo({top:document.querySelector(hash).getBoundingClientRect().top + scrollY,behavior:'instant'});
              const link = area.querySelector('[href="' + hash + '"]');
              const deadline = performance.now() + 10000;
              while (!link.hasAttribute('aria-current')) {
                if (performance.now() > deadline) throw new Error('timed out waiting for aria-current on ' + hash);
                await new Promise(requestAnimationFrame);
              }
              const from = apart(at(0),old);
              settle();
              const start = -parseFloat(getComputedStyle(line).strokeDashoffset), front = start + parseFloat(line.style.strokeDasharray);
              // Lengths past the end of the path also give its last point, so check that the line fits.
              return {from,ends:[...[start,front].map(length => apart(at(length),middle(link))),front - line.getTotalLength()]};
            },hash);
            // A long jump passes other numbers, so its line may already be a little on its way.
            assert.ok(from < 20 && ends.every(off => off < .1),hash + ': ' + [from,...ends]);
            assert.deepEqual(await positions(),start);
          }
        }
      });

      test('narrow desktop links share one row and keep their positions through the last step', async t => {
        const {page} = await openPage(t, pool, {viewport:{width:320,height:568}});
        await page.addInitScript(() => { HTMLCanvasElement.prototype.getContext = () => null; });
        await page.goto(file('index.html'));
        await page.evaluate(() => document.fonts.ready);
        const next = page.locator('.next');
        const links = page.locator('.steps a');
        const row = () => links.evaluateAll(links => {
          const box = document.querySelector('.next').getBoundingClientRect();
          const rail = document.querySelector('.rail').getBoundingClientRect();
          const art = document.querySelector('.visual').getBoundingClientRect();
          if (rail.bottom > innerHeight || rail.top < art.bottom) throw Error('step row overlaps artwork or screen edge');
          return links.map(link => {
            const {x,y,width,height} = link.getBoundingClientRect();
            if (y !== box.y || height !== box.height || width < 32) throw Error('misaligned or narrow step');
            if (getComputedStyle(link,'::before').content !== 'none') throw Error('extra step caption');
            return x;
          });
        });
        await links.first().waitFor();
        await page.setViewportSize({width:568,height:320});
        await row();
        await page.setViewportSize({width:320,height:568});
        const start = await row();
        assert.equal(await next.innerText(),'Next');
        assert.equal(await next.getAttribute('aria-description'),'Shortcut');
        await links.nth(4).click();
        await page.waitForSelector('.steps [href="#select"][aria-current]');
        assert.equal(await next.getAttribute('aria-description'),'Clipboard');
        assert.deepEqual(await row(),start);
        await next.click();
        await page.waitForSelector('.steps [href="#copied"][aria-current]');
        assert.equal(await next.innerText(),'Features');
        assert.equal(await next.getAttribute('aria-description'),null);
        assert.deepEqual(await row(),start);
        await next.click();
        await page.waitForURL(/#features$/);
      });

      test('both return links on How we tested have the same space after their sections', async t => {
        const {page} = await openPage(t, pool);
        await page.goto(file('how-we-tested.html'));
        for (const width of [390,1440]) {
          await page.setViewportSize({width,height:844});
          const gaps = await page.locator('.method .source').evaluateAll(links => links.slice(1).map(link =>
            link.getBoundingClientRect().top - link.previousElementSibling.getBoundingClientRect().bottom));
          assert.equal(gaps.length,2);
          assert.ok(gaps[0] >= 32 && Math.abs(gaps[1] - gaps[0]) < 1, 'return link gaps ' + gaps);
        }
      });

      test('the step line turns back from where it is', async t => {
        const {page} = await openPage(t, pool, {viewport:{width:1200,height:760}});
        await page.addInitScript(() => { HTMLCanvasElement.prototype.getContext = () => null; });
        await page.goto(file('index.html'));
        await page.waitForSelector('.steps [aria-current]');
        const jumps = await page.evaluate(async () => {
          const line = document.querySelector('.step-line path');
          const shown = () => {
            const from = -parseFloat(getComputedStyle(line).strokeDashoffset), length = parseFloat(line.style.strokeDasharray);
            return Array.from({length:101},(_,i) => line.getPointAtLength(from + length*i/100));
          };
          const apart = (a,b) => Math.max(...a.map(p => Math.min(...b.map(q => Math.hypot(p.x-q.x,p.y-q.y)))));
          const go = async (hash,time) => {
            scrollTo({top:document.querySelector(hash).getBoundingClientRect().top + scrollY,behavior:'instant'});
            const deadline = performance.now() + 10000;
            while (!document.querySelector('.steps [href="' + hash + '"][aria-current]')) {
              if (performance.now() > deadline) throw new Error('timed out waiting for step ' + hash);
              await new Promise(requestAnimationFrame);
            }
            const [move] = line.getAnimations();
            move.playbackRate = 0;
            const start = shown();
            move.currentTime = time;
            return start;
          };
          const jumps = [];
          // From unwinding, from the run along the bottom and from halfway round the new number.
          for (const time of [150,450,750]) {
            await go('#press',time);
            // One step at a time, so nothing moves on the way past other numbers.
            for (const hash of ['#capture','#top','#capture']) {
              const before = shown(), after = await go(hash,time);
              jumps.push(Math.max(apart(before,after),apart(after,before)));
            }
            await go('#top',0);
            line.getAnimations()[0].cancel();
          }
          return jumps;
        });
        assert.ok(jumps.every(jump => jump < 2),'jumps ' + jumps);
      });

      test('a jump to a step arrives when the layout changes on the way', async t => {
        const {page} = await openPage(t, pool, {viewport:{width:1440,height:900}});
        await page.addInitScript(() => { HTMLCanvasElement.prototype.getContext = () => null; });
        await page.goto(file('index.html'));
        await page.locator('.steps [href="#copied"]').press('Enter');
        await page.waitForFunction(() => scrollY > 50);
        assert.ok(await page.evaluate(() => {
          const story = document.querySelector('.story');
          story.style.height = story.offsetHeight + 40 + 'px';
          return document.querySelector('#copied').getBoundingClientRect().top;
        }) > 1000,'still on the way');
        await page.waitForFunction(() => Math.abs(document.querySelector('#copied').getBoundingClientRect().top) < 1,null,{timeout:5000});
        // Arrived, the reader's own place counts again.
        await page.waitForTimeout(300);
        await page.evaluate(() => scrollBy({top:-900,behavior:'instant'}));
        await page.waitForTimeout(100);
        await page.evaluate(() => { document.querySelector('.story').style.height = ''; });
        await page.waitForTimeout(300);
        assert.ok(await page.evaluate(() => document.querySelector('#copied').getBoundingClientRect().top) > 600);
      });

      test('the intro keeps its step when the layout changes', async t => {
        const {page} = await openPage(t, pool, {viewport:{width:1440,height:900}});
        await page.addInitScript(() => { HTMLCanvasElement.prototype.getContext = () => null; });
        await page.goto(file('index.html'));
        const at = hash => page.waitForFunction(hash => document.querySelector('.steps [aria-current]').hash === hash &&
          Math.abs(document.querySelector(hash).getBoundingClientRect().top) <= 1, hash, {timeout:5000});
        await page.evaluate(() => document.querySelector('#select').scrollIntoView({behavior:'instant'}));
        await at('#select');
        for (const [width,height] of [[880,900],[720,450],[390,844],[844,390],[1440,900]]) {
          await page.setViewportSize({width,height});
          await at('#select');
        }
        await page.emulateMedia({reducedMotion:'reduce'});
        await page.waitForFunction(() => Math.abs(document.querySelector('.story').getBoundingClientRect().top) <= 1);
      });

      test('full-width sections alternate and the slip lines up with the speed comparison', async t => {
        const {page} = await openPage(t, pool, {reducedMotion:'reduce'});
        await page.goto(file('index.html'));
        await page.evaluate(() => document.fonts.ready);
        for (const width of [320,390,1024,1440,2560,3840]) {
          await page.setViewportSize({width,height:900});
          const result = await page.evaluate(() => {
            const box = sel => document.querySelector(sel).getBoundingClientRect();
            const sample = box('#text .sample');
            const space = box('#speed .intro').top - Math.max(box('#text .about').bottom,sample.bottom);
            const sections = ['.story','#features','#text','#speed','#faq','#get','footer'];
            const style = sel => getComputedStyle(document.querySelector(sel));
            const inset = parseFloat(style('#speed').paddingTop);
            const offsets = [sample.x - box('#speed .benchmark').x, space - 2*inset];
            const colours = sections.map(sel => style(sel).backgroundColor);
            return {offsets, colours, widths:sections.map(sel => box(sel).width)};
          });
          assert.ok(result.offsets.every(n => Math.abs(n) < 1), width + ' px, offsets ' + result.offsets);
          assert.ok(result.widths.every(n => n === width));
          const [pageColour,paper] = result.colours;
          assert.notEqual(pageColour,paper);
          assert.deepEqual(result.colours,[pageColour,paper,pageColour,paper,pageColour,paper,pageColour]);
        }

        // On a tall screen the last section cannot reach the top of the viewport.
        await page.setViewportSize({width:2560,height:1440});
        await page.locator('header .compact').click();
        await page.waitForFunction(() => scrollY + innerHeight >= document.documentElement.scrollHeight - 1);
        await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
        assert.equal(await page.locator('nav [aria-current=location]').getAttribute('href'),'#get');
      });

      test('contrast themes keep the speed bars and idle checkbox visible', async t => {
        const {page} = await openPage(t, pool, {forcedColors:'active',reducedMotion:'reduce'});
        await page.goto(file('index.html'));
        const painted = await page.evaluate(() => {
          const css = sel => getComputedStyle(document.querySelector(sel));
          return css('.track i').backgroundColor !== css('.track').backgroundColor &&
            css('.settings input').appearance !== 'none' && css('.axis').backgroundImage !== 'none';
        });
        assert.ok(painted);
        // Chromium paints ordinary backgrounds in the page colour.
        await page.setViewportSize({width:390,height:844});
        const signs = await page.evaluate(() => [['#menu span','::before'],['summary','::before'],['summary','::after']].map(([sel,part]) =>
          getComputedStyle(document.querySelector(sel),part).backgroundColor !== getComputedStyle(document.body).backgroundColor));
        assert.deepEqual(signs,[true,true,true]);
        assert.equal(await page.evaluate(() => getComputedStyle(document.documentElement).scrollbarColor),'auto');
      });

      test('the navigation underline follows the label and fades at Download', async t => {
        const {page} = await openPage(t, pool);
        await page.goto(file('index.html'));
        await page.evaluate(() => document.fonts.ready);
        const aligned = hash => page.waitForFunction(hash => {
          const nav = document.querySelector('nav'), link = nav.querySelector('[aria-current]');
          if (link?.hash !== hash) return false;
          const line = getComputedStyle(nav,'::after');
          const left = nav.getBoundingClientRect().left + parseFloat(line.left) + parseFloat(line.translate);
          const box = link.getBoundingClientRect(), pad = parseFloat(getComputedStyle(link).paddingLeft);
          return line.opacity === '1' && Math.abs(left - box.left - pad) < 1 &&
            Math.abs(parseFloat(line.width) - box.width + 2*pad) < 1;
        },hash);
        await aligned('#capture');
        // Resize while at rest. Resizing during a native smooth scroll can interrupt it.
        await page.setViewportSize({width:768,height:1024});
        await page.locator('#menu').waitFor({state:'visible'});
        await page.setViewportSize({width:1920,height:1080});
        await aligned('#capture');
        await page.locator('nav a[href="#speed"]').click();
        await aligned('#speed');
        await page.locator('header .compact').click();
        await page.waitForFunction(() => getComputedStyle(document.querySelector('nav'),'::after').opacity === '0');
      });

      test('a toolbar resize neither clears the drawing nor skips the camera movement', async t => {
        const {page} = await openPage(t, pool, {viewport:{width:402,height:680}});
        await page.goto(file('index.html'));
        await page.evaluate(() => document.fonts.ready);
        if (await hasWebGL2(page))
          await page.waitForSelector('.visual.ready');
        const first = await page.evaluate(async () => {
          const canvas = document.querySelector('.visual canvas');
          let writes = 0;
          const observer = new MutationObserver(records => { writes += records.length; });
          observer.observe(canvas,{attributes:true,attributeFilter:['width','height']});
          document.getElementById('copied').scrollIntoView({behavior:'instant'});
          dispatchEvent(new Event('resize'));
          await new Promise(requestAnimationFrame);
          await new Promise(requestAnimationFrame);
          observer.disconnect();
          return {writes,step:document.querySelector('[aria-current=step]').hash};
        });
        assert.equal(first.writes,0,'resizing a canvas clears the picture even at the same size');
        assert.notEqual(first.step,'#copied');
        await page.waitForSelector('.visual.copied');
      });

      test('the mobile demo underline slides to the selected tab and follows a resize', async t => {
        const {page} = await openPage(t, pool, {viewport:{width:390,height:844},hasTouch:true,isMobile:true});
        await page.goto(file('index.html'));
        await page.evaluate(() => document.querySelector('#features').scrollIntoView({behavior:'instant'}));
        const tabs = page.locator('.choices');
        const marker = () => tabs.evaluate(row => {
          const line = getComputedStyle(row,'::after'), tab = row.querySelector('[aria-pressed=true]');
          const width = parseFloat(line.width), box = tab.getBoundingClientRect();
          const left = row.getBoundingClientRect().left + width * parseFloat(line.translate) / 100;
          return line.content !== 'none' && Math.abs(left - box.left) < 1 && Math.abs(width - box.width) < 1;
        });
        assert.ok(await marker());
        await tabs.evaluate(row => {
          window.slide = new Promise((resolve, reject) => {
            const timer = setTimeout(() => reject(new Error('demo underline transitionend timed out')), 10000);
            row.addEventListener('transitionend', event => {
              if (event.pseudoElement === '::after' && event.propertyName === 'translate') {
                clearTimeout(timer);
                resolve(true);
              }
            });
          });
        });
        await tabs.locator('[data-demo=record]').tap();
        await page.evaluate(() => window.slide);
        assert.ok(await marker());
        await page.setViewportSize({width:768,height:1024});
        assert.ok(await marker());
        await page.emulateMedia({reducedMotion:'reduce'});
        await tabs.locator('[data-demo=markup]').press('Enter');
        assert.ok(await marker());
        // At double text size even the longest label must stay inside its column.
        await page.setViewportSize({width:320,height:640});
        await tabs.locator('button').evaluateAll(buttons => {
          for (const button of buttons) button.style.fontSize = '24px';
        });
        await tabs.locator('[data-demo=record]').tap();
        assert.ok(await marker());
        assert.ok(await tabs.evaluate(row => [...row.querySelectorAll('button')].every(button =>
          button.scrollWidth <= button.clientWidth + 1) && document.documentElement.scrollWidth <= innerWidth));
        await page.setViewportSize({width:901,height:900});
        assert.equal(await tabs.evaluate(row => getComputedStyle(row,'::after').content),'none');
      });

      test('the larger seek thumb keeps the same travel and keyboard increments', async t => {
        const {page} = await openPage(t, pool, {viewport:{width:320,height:640},reducedMotion:'reduce'});
        await page.goto(file('index.html'));
        await page.evaluate(() => document.querySelector('#features').scrollIntoView({behavior:'instant'}));
        const seek = page.locator('.transport input');
        const scale = () => seek.evaluate(el => getComputedStyle(el).getPropertyValue('--seek-scale'));
        const box = await seek.boundingBox();
        assert.equal(box.height,44);
        assert.equal(await scale(),'');
        await seek.hover();
        const enlarged = await scale();
        assert.ok(enlarged);
        // The unscaled 12 px thumb travels between centres 6 px in from either end.
        await page.mouse.click(box.x + 6 + (box.width - 12) / 4,box.y + 22);
        assert.equal(await seek.inputValue(),'250');
        await page.mouse.move(0,0);
        await page.locator('.replay').focus();
        await page.keyboard.press('Tab');
        assert.equal(await scale(),enlarged);
        await page.keyboard.press('ArrowRight');
        assert.equal(await seek.inputValue(),'251');
        assert.deepEqual(await seek.boundingBox(),box);
      });

      test('keyboard navigation highlights the comparison link and fades both demo icons', async t => {
        const {page} = await openPage(t, pool, {viewport:{width:1440,height:900}});
        await page.goto(file('index.html'));
        await page.evaluate(() => document.querySelector('#desk').scrollIntoView({behavior:'instant'}));
        const comparison = page.locator('.stage a[href="#speed"]');
        await comparison.waitFor({state:'visible'});
        await comparison.focus();
        await page.waitForFunction(() => {
          const link = document.querySelector('.stage a[href="#speed"]');
          return link.matches(':focus-visible') && getComputedStyle(link).color === getComputedStyle(link).getPropertyValue('--blue');
        });
        const markup = page.locator('[data-demo="markup"]');
        await markup.focus();
        await page.evaluate(() => {
          window.fadingIcons = new Set();
          document.querySelector('.choices').addEventListener('transitionrun', event => {
            if (event.target.localName === 'svg' && event.propertyName === 'color')
              fadingIcons.add(event.target.closest('button').dataset.demo);
          });
        });
        await markup.press('Enter');
        await page.waitForFunction(() => fadingIcons.has('zones') && fadingIcons.has('markup'));
      });

      test('a vertical swipe on the slip scrolls the page and restores the selected words', async t => {
        const {page} = await openPage(t, pool, {viewport:{width:390,height:844},hasTouch:true,isMobile:true,reducedMotion:'reduce'});
        await page.goto(file('index.html'));
        await page.evaluate(() => document.fonts.ready);
        const slip = page.locator('.extract');
        await slip.evaluate(el => el.scrollIntoView({block:'center',behavior:'instant'}));
        const box = await slip.boundingBox();
        const client = await page.context().newCDPSession(page);
        const start = await page.evaluate(() => scrollY);
        const text = page.locator('#text output');
        const before = await text.textContent();
        for (let dy = 0; dy <= 180; dy += 20) {
          await client.send('Input.dispatchTouchEvent', {type:dy ? 'touchMove' : 'touchStart',
            touchPoints:[{x:box.x + box.width/2,y:box.y + box.height*.7 - dy}]});
        }
        await client.send('Input.dispatchTouchEvent', {type:'touchEnd',touchPoints:[]});
        assert.ok(await page.evaluate(() => scrollY) > start + 80);
        assert.equal(await text.textContent(),before);
      });

      test('the slip marks selected words in forced colours', async t => {
        const {page} = await openPage(t, pool, {forcedColors:'active'});
        await page.goto(file('index.html'));
        const marks = await page.locator('.picked span').evaluateAll(rows => rows.map(row => {
          const style = getComputedStyle(row);
          return {visible:style.opacity !== '0', width:row.offsetWidth,
            outlined:parseFloat(style.outlineWidth) >= 2 && style.outlineStyle === 'solid',
            transparent:style.backgroundColor.endsWith(', 0)')};
        }));
        const visible = marks.filter(mark => mark.visible);
        assert.equal(visible.length,2);
        assert.ok(visible.every(mark => mark.width > 0 && mark.outlined && mark.transparent));
      });

      // Dedicated browser instance: WEBGL_lose_context resets the GPU context intentionally.
      test('losing the GPU while the 3D is built keeps the still, and the 3D returns with it', async t => {
        const browser = await chromium.launch({channel:'chromium'});
        t.after(() => closeBrowser(browser));
        const page = await browser.newPage({viewport:{width:1440,height:900}});
        await page.addInitScript(() => {
          // Lose the context in the first pause after the renderer exists.
          const create = WebGL2RenderingContext.prototype.createTexture;
          let gl;
          WebGL2RenderingContext.prototype.createTexture = function() { gl ??= this; return create.call(this); };
          scheduler.yield = async () => {
            await new Promise(resolve => setTimeout(resolve));
            if (!gl || window.gpu) return;
            window.gpu = gl.getExtension('WEBGL_lose_context');
            gpu.loseContext();
            await new Promise(resolve => setTimeout(resolve, 100));
          };
        });
        await page.goto(file('index.html'));
        if (!await hasWebGL2(page)) return t.skip('no WebGL');
        await page.waitForFunction(() => window.gpu);
        await page.waitForTimeout(1500);
        assert.equal(await page.locator('.still img').evaluate(img => getComputedStyle(img).visibility), 'visible');
        assert.equal(await page.locator('.visual.ready').count(), 0);
        await page.evaluate(() => gpu.restoreContext());
        await page.locator('.visual.ready').waitFor({state:'attached'});
      });

      // The local fallback uses Windows' Arial. Force the late swap even on a warm cache.
      if (process.platform === 'win32') test('the headline stays put when Manrope arrives', async t => {
        const {page} = await openPage(t, pool, {reducedMotion:'reduce'});
        await page.goto(file('index.html'));
        for (const [width,height] of [[390,844],[1440,900],[1920,1080],[2560,1440]]) {
          await page.setViewportSize({width,height});
          const [before,after] = await page.evaluate(async () => {
            async function lines() {
              const range = document.createRange();
              range.selectNodeContents(document.querySelector('h1'));
              range.getBoundingClientRect();
              await document.fonts.ready;
              return [...range.getClientRects()].filter(r => r.width).map(r => [r.x,r.y,r.height]);
            }
            document.body.style.fontFamily = '"Manrope fallback",Arial,sans-serif';
            const local = await lines();
            document.body.style.fontFamily = '';
            return [local, await lines()];
          });
          assert.equal(after.length,2);
          assert.deepEqual(before,after,width + ' px');
        }
      });

      test('the opening still fits the space it gets', async t => {
        for (const [width, height, deviceScaleFactor, name] of [[390,844,3,'shortcut-1200'], [844,390,2,'shortcut-1200'],
          [1920,1080,1,'shortcut-1200'], [1920,1080,2,'shortcut']]) {
          const {page, close} = await openPage(t, pool, {viewport:{width,height}, deviceScaleFactor, reducedMotion:'reduce'});
          const images = [];
          page.on('request', request => { if (/\/shortcut(-1200)?\.webp$/.test(request.url())) images.push(request.url().split('/').pop()); });
          await page.goto(file('index.html'));
          assert.equal(await page.locator('.still img').evaluate(img => img.currentSrc.split('/').pop()), name + '.webp', width + ' px');
          assert.deepEqual([...new Set(images)], [name + '.webp']);
          await close();
        }
      });

      test('reduced motion skips the 3D bundle and autoplay', async t => {
        const {page} = await openPage(t, pool, { reducedMotion:'reduce' });
        const requests = [];
        page.on('request', request => requests.push(request.url()));
        await page.goto(file('index.html'));
        assert.ok(await page.locator('.stage').evaluate(stage =>
          stage.dispatchEvent(new WheelEvent('wheel', {deltaY:120,cancelable:true}))));
        await page.locator('nav a[href="#features"]').click();
        await page.locator('video').waitFor();
        assert.ok(await page.locator('video').evaluate(el => el.paused));
        assert.deepEqual(requests.filter(u => /\/(hardware|three)\./.test(new URL(u).pathname)), []);
      });

      registerSharedEngineTests(chromium, pool);
    });
  }

  if (wantBrowser('firefox')) {
    describe('firefox', {concurrency: false}, () => {
      const pool = createBrowserPool(firefox);
      after(() => pool.closeAll());
      registerSharedEngineTests(firefox, pool);
    });
  }

  if (wantBrowser('webkit')) {
    describe('webkit', {concurrency: false}, () => {
      const pool = createBrowserPool(webkit);
      after(() => pool.closeAll());

      test('WebKit reserves room for every demo description after a phone resize', async t => {
        const {page} = await openPage(t, pool, {viewport:{width:390,height:844},isMobile:true,hasTouch:true});
        await page.goto(file('index.html'));
        await page.evaluate(() => document.fonts.ready);
        const tabs = page.locator('.choices');
        // The translated entrance animation can round the two screen edges
        // differently in WebKit. Compare the exact layout height before transforms.
        const height = () => tabs.evaluate(el => parseFloat(getComputedStyle(el).height));
        const before = await height();
        await page.setViewportSize({width:320,height:844});
        const resized = await height();
        // The text recognition description gains a third line at this width.
        assert.ok(resized > before);
        assert.ok(await tabs.evaluate(row => [...row.querySelectorAll('p')].every(p => p.scrollHeight <= p.clientHeight)));
        await tabs.locator('[data-demo=extractor]').tap();
        assert.equal(await height(),resized);
      });

      registerSharedEngineTests(webkit, pool);
    });
  }
});
