function control(button, symbol, label) {
  button.querySelector('use').setAttribute('href', '#' + symbol);
  button.setAttribute('aria-label', label);
  button.title = label;
}

let video = one('video');
const reel = one('.reel');
const movie = one('.movie');
const seek = one('.transport input');
const clock = one('.time');
const seekHint = one('.seek-hint');
const expand = one('.expand');
const theater = one('dialog');
const player = one('.player');
const demos = all('[data-demo]');
const format = video.canPlayType('video/mp4; codecs="avc1.42E01E"') ? 'mp4' : 'webm';
let visible = false, enoughVisible = false, requestedPlay = false, autoPlay = !reduced.matches;
let currentDemo = demos[0];

function asset(path) { return path; }

// Where the player is small, a 1280 px copy of the demo looks the same. When it needs more,
// the full file gets ready behind the copy and takes over at the same moment. If it fails,
// the copy plays on.
let fullSize, fullFailed, resumeAt = 0;
let next, stage, aimed, target, tries, since, giveUpAt;
// How far ahead the full file waits, in seconds.
let lead = 1.2;

// The place in the demo from 0 to 1. While a file is on its way, the place to start it from.
function position() {
  return video.readyState ? video.currentTime / video.duration : resumeAt;
}

function moveTo(place) {
  resumeAt = video.readyState ? 0 : place;
  if (video.readyState) video.currentTime = place * video.duration;
  stage = 'load';
}

function source(full) {
  return asset('media/' + currentDemo.dataset.demo + (full ? '.' : '-720.') + format);
}

function openDemo(full, place) {
  dropNext();
  fullSize = full;
  resumeAt = place;
  video.dataset.loaded = currentDemo.dataset.demo;
  video.preload = 'metadata';
  video.src = source(full);
}

function loadDemo() {
  const loaded = video.dataset.loaded === currentDemo.dataset.demo;
  const full = !fullFailed && video.clientWidth * devicePixelRatio > 1280;
  if (!loaded) return openDemo(full, 0);
  if (fullSize) return;
  if (!full) dropNext();
  else if (!video.readyState) openDemo(true, position());
  else if (!next) prepareNext();
}

function release(element) {
  element.removeAttribute('src');
  element.load();
  element.remove();
}

function dropNext() {
  if (!next) return;
  const element = next;
  next = null;
  release(element);
}

function stopTrying() {
  fullFailed = true;
  dropNext();
}

function prepareNext() {
  next = document.createElement('video');
  for (const {name, value} of video.attributes) if (name !== 'src') next.setAttribute(name, value);
  next.className = 'next-size';
  next.setAttribute('aria-hidden', 'true');
  next.muted = true;
  next.preload = 'auto';
  aimed = NaN;
  // Bound the entire upgrade, including a stalled download or paused seek.
  giveUpAt = performance.now() + (video.duration || 0) * 1000 + 8000;
  stage = 'load';
  const element = next;
  element.onerror = () => {
    if (next === element) stopTrying();
  };
  element.src = source(true);
  video.after(element);
  requestAnimationFrame(() => matchNext(element));
}

function playNext() {
  const element = next;
  element.play().catch(error => {
    if (error.name !== 'AbortError' && next === element) stopTrying();
  });
}

// Bring the hidden full file to the moment on screen, then exchange the two. It waits as a
// still a little ahead and starts when the one on screen gets there. If it was not ready in
// time, it stays until the loop comes round to that frame. Some players stop for a while at
// each seek and each change of speed, so it does those as seldom as it can.
function matchNext(element) {
  if (next !== element) return;
  const now = performance.now();
  if (now > giveUpAt) return stopTrying();
  requestAnimationFrame(() => matchNext(element));
  if (!next.readyState || video.seeking) return;
  if (video.paused) return matchStill();
  aimed = NaN;
  const length = next.duration;
  if (stage === 'load') {
    // Some players load no more than the first frame before they are started.
    if (next.paused) playNext();
    if (next.readyState < 3) return;
    next.pause();
    if (next.playbackRate !== 1) next.playbackRate = 1;
    next.currentTime = (video.currentTime + lead) % length;
    since = now;
    stage = 'seek';
    return;
  }
  if (next.seeking || next.readyState < 2) return;
  if (stage === 'seek') {
    // Leave the next demo as much time as this one took, and some more.
    lead = Math.max(.5, Math.min(2, (now - since) / 1000 * 1.5 + .2));
    waitThere();
  }
  // How far the one on screen is past a moment, across the loop.
  const past = time => (video.currentTime - time + length * 1.5) % length - length / 2;
  if (stage === 'start') {
    if (Math.abs(next.currentTime - target) < .04) return;
    // After a whole round, a small jump is better than no sharp picture.
    if (Math.abs(past(next.currentTime)) < (now - since > 4000 ? 1 : .4)) {
      stage = 'steer';
      since = now;
    } else {
      next.pause();
      waitThere();
    }
  }
  if (stage === 'steer') {
    // Close what is left with one change of speed, and one back.
    const gap = past(next.currentTime), speed = next.playbackRate;
    if (now - since > 1500 || Math.abs(gap) < .02 || gap * (speed - 1) < 0) {
      if (speed === 1) return swapNext();
      next.playbackRate = 1;
      since = now;
      stage = 'settle';
    } else if (speed === 1) next.playbackRate = gap > 0 ? 1.5 : .5;
    return;
  }
  if (stage === 'settle') {
    if (now - since > 100) swapNext();
    return;
  }
  const late = past(target);
  if (late < 0) stage = 'wait';
  if (stage === 'wait' && late > -.3) {
    // A slow page draws too seldom to catch the moment from here.
    stage = 'start';
    setTimeout(() => {
      if (next === element && stage === 'start') playNext();
    }, late * -1000);
  }
}

// Some players land a few frames beside the time they were given.
function waitThere() {
  target = next.currentTime;
  stage = 'missed';
}

function matchStill() {
  if (!next.paused) next.pause();
  if (next.playbackRate !== 1) next.playbackRate = 1;
  stage = 'load';
  if (aimed !== video.currentTime) {
    next.currentTime = aimed = video.currentTime;
    tries = 0;
  } else if (!next.seeking && next.readyState > 1) {
    // WebKit can lose a seek made while the file is loading.
    if (Math.abs(next.currentTime - aimed) > .15) {
      if (++tries > 3) return stopTrying();
      next.currentTime = aimed;
    } else {
      // Give the frame time to be drawn behind the one on screen.
      since ||= performance.now();
      if (performance.now() - since > 50) swapNext();
      return;
    }
  }
  since = 0;
}

function swapNext() {
  stopFollow();
  const old = video;
  video = next;
  next = null;
  fullSize = true;
  video.removeAttribute('class');
  video.removeAttribute('aria-hidden');
  watch(video);
  release(old);
  progress();
  if (!video.paused) video.onplaying();
}

function resizeDemo() {
  if (video.dataset.loaded) loadDemo();
  syncPlayback();
}
new ResizeObserver(resizeDemo).observe(one('.footage'));

function startVideo() {
  loadDemo();
  video.play().catch(error => {
    if (error.name !== 'AbortError' && video.paused) {
      control(movie, 'play', 'Play demonstration');
      showPoster();
    }
  });
}

function syncPlayback() {
  const inView = visible && (!phone.matches || enoughVisible || requestedPlay);
  if (autoPlay && (inView || theater.open) && !document.hidden) startVideo();
  else {
    video.pause();
    next?.pause();
    stage = 'load';
  }
}

function stamp(seconds) {
  return '0:' + String(Math.floor(seconds)).padStart(2, '0');
}

function progress() {
  if (!Number.isFinite(video.duration) || !video.duration || resumeAt) return;
  const played = Math.round(video.currentTime / video.duration * seek.max);
  if (played !== seek.valueAsNumber) {
    seek.value = played;
    seek.style.setProperty('--played', played / 10 + '%');
  }
  const time = stamp(video.currentTime) + ' / ' + stamp(video.duration);
  if (clock.textContent !== time) {
    clock.textContent = time;
    seek.setAttribute('aria-valuetext', time);
  }
}

one('.replay').onclick = () => {
  loadDemo();
  moveTo(0);
  requestedPlay = autoPlay = true;
  syncPlayback();
};

seek.onpointermove = event => {
  if (event.pointerType === 'touch' || !Number.isFinite(video.duration)) return;
  const {left, width} = seek.getBoundingClientRect();
  const fraction = Math.min(1, Math.max(0, (event.clientX - left) / width));
  seekHint.style.left = fraction * 100 + '%';
  seekHint.textContent = stamp(video.duration * fraction);
};
seek.onpointerleave = seek.onpointercancel = () => {
  seekHint.textContent = '';
};
seek.oninput = () => {
  seek.style.setProperty('--played', seek.value / 10 + '%');
  if (!video.dataset.loaded) loadDemo();
  moveTo(seek.value / seek.max);
};
let frame, frameVideo;
function stopFollow() {
  if (!frame) return;
  if (frameVideo?.cancelVideoFrameCallback) frameVideo.cancelVideoFrameCallback(frame);
  else cancelAnimationFrame(frame);
  frame = frameVideo = null;
}
function followPlayback() {
  frame = frameVideo = null;
  progress();
  if (video.paused || reduced.matches) return;
  if (video.requestVideoFrameCallback) {
    frameVideo = video;
    frame = video.requestVideoFrameCallback(followPlayback);
  } else {
    frame = requestAnimationFrame(followPlayback);
  }
}
movie.onclick = () => {
  requestedPlay = autoPlay = video.paused;
  syncPlayback();
};

// Keep one snapshot over the decoder. If interrupted, start from the
// composite the visitor actually sees, including the unfinished fade.
let cover, fade;
function clearCover() {
  fade?.cancel();
  cover?.remove();
  cover = fade = null;
}

function coverVideo() {
  if (reduced.matches || video.readyState < 2 || (cover && !fade)) return;
  const snapshot = document.createElement('canvas');
  snapshot.className = 'frame';
  snapshot.width = Math.min(video.videoWidth, video.clientWidth * devicePixelRatio);
  snapshot.height = Math.round(snapshot.width * video.videoHeight / video.videoWidth);
  const ctx = snapshot.getContext('2d', {alpha:false});
  if (!ctx) return;
  ctx.drawImage(video, 0, 0, snapshot.width, snapshot.height);
  if (cover) {
    ctx.globalAlpha = Number(getComputedStyle(cover).opacity);
    ctx.drawImage(cover, 0, 0, snapshot.width, snapshot.height);
    clearCover();
  }
  cover = snapshot;
  video.after(cover);
}

function revealDemo() {
  if (!cover || fade) return;
  fade = cover.animate([{opacity:1},{opacity:0}], {
    duration:340, easing:'cubic-bezier(.36,0,.2,1)', fill:'forwards'
  });
  fade.onfinish = event => {
    if (event.target === fade) clearCover();
  };
}

// A paused player can show its poster without decoding a video frame.
function showPoster() {
  if (!cover || fade) return;
  const poster = new Image();
  poster.src = video.poster;
  const done = () => {
    if (poster.src === video.poster && (video.paused || video.error)) revealDemo();
  };
  poster.decode().then(done, done);
}

function failDemo() {
  if (fullSize) {
    fullFailed = true;
    openDemo(false, position());
    syncPlayback();
    return;
  }
  // Nothing to play: back to the poster, as before the first Play. The next one asks again.
  stopFollow();
  dropNext();
  requestedPlay = autoPlay = fullFailed = false;
  delete video.dataset.loaded;
  video.removeAttribute('src');
  video.load();
  control(movie, 'play', 'Play demonstration');
  seek.value = 0;
  seek.style.setProperty('--played', '0%');
  clock.textContent = '';
  seek.removeAttribute('aria-valuetext');
  showPoster();
}

// The element on screen changes when the full file takes over. Events that the old one
// still had waiting must not reach the controls.
function watch(element) {
  const handle = (type, action) => {
    element['on' + type] = () => { if (element === video) action(); };
  };
  handle('loadedmetadata', () => {
    if (resumeAt) video.currentTime = resumeAt * video.duration;
    resumeAt = 0;
  });
  handle('timeupdate', progress);
  handle('durationchange', progress);
  handle('playing', () => {
    stopFollow();
    followPlayback();
  });
  handle('play', () => control(movie, 'pause', 'Pause demonstration'));
  handle('pause', () => {
    stopFollow();
    if (video.paused) control(movie, 'play', 'Play demonstration');
  });
  handle('click', movie.onclick);
  handle('error', failDemo);
  const shown = () => requestAnimationFrame(() => {
    if (video.readyState >= 2 && !video.seeking) revealDemo();
  });
  handle('loadeddata', shown);
  handle('seeked', shown);
}
watch(video);

for (const [index, button] of demos.entries()) {
  button.onclick = () => {
    if (currentDemo === button) return;
    coverVideo();
    currentDemo = button;
    requestedPlay = autoPlay;
    fullFailed = false;
    for (const other of demos) other.setAttribute('aria-pressed', other === button);
    button.parentElement.style.setProperty('--demo-index', index);
    video.poster = asset('media/' + button.dataset.demo + '.webp');
    video.setAttribute('aria-label', button.querySelector('span').textContent);
    video.setAttribute('aria-describedby', button.getAttribute('aria-describedby'));
    seekHint.textContent = '';
    loadDemo();
    syncPlayback();
    if (video.paused) showPoster();
  };
}

expand.onclick = () => {
  if (theater.open) return theater.close();
  theater.append(reel);
  expand.setAttribute('aria-label', 'Close enlarged demonstration');
  theater.showModal();
  fullFailed = false;
  expand.focus({preventScroll:true});
  resizeDemo();
};
theater.onclick = event => {
  if (event.target === theater) theater.close();
};
theater.onclose = () => {
  player.append(reel);
  expand.setAttribute('aria-label', 'Enlarge demonstration');
  expand.focus({preventScroll:true});
  resizeDemo();
  requestAnimationFrame(() => {
    if (!theater.open && document.activeElement === document.body) expand.focus({preventScroll:true});
  });
};
new IntersectionObserver(entries => {
  // Reflow can move the player out and back in during one observer batch.
  const entry = entries.at(-1);
  visible = entry.isIntersecting;
  enoughVisible = entry.intersectionRatio >= .5;
  if (!visible && !theater.open) requestedPlay = false;
  syncPlayback();
}, {threshold:[0,.5]}).observe(player);
document.addEventListener('visibilitychange', syncPlayback);

// Reserve the full scroll distance before a resize or anchor jump can
// reach the demos, even while the renderer is still downloading.
const storyTiming = (() => {
  // Stretch the two moves after the desk, keeping the previous stops in place.
  const duration = 1.68, deskStop = .905, stretch = 1.23;
  const scrollAt = t => t <= deskStop ? t : deskStop + (t-deskStop)*stretch;
  const sceneAt = s => s <= deskStop ? s : deskStop + (s-deskStop)/stretch;
  return {duration,deskStop,scrollAt,sceneAt,scrollLength:scrollAt(duration)};
})();
one('.story').style.setProperty('--duration',storyTiming.scrollLength);

// Phones go straight from the headline to the demos. Load the scroll
// story once, only when a larger layout actually needs it.
let storyLoaded = false;
function layoutStory() {
  root.classList.toggle('motion', !reduced.matches && !root.classList.contains('story-failed'));
  if (!phone.matches && !storyLoaded) {
    storyLoaded = true;
    const script = document.createElement('script');
    script.src = one('#story-script').href;
    script.onerror = () => {
      root.classList.add('story-failed');
      root.classList.remove('motion');
      setOverviewLink();
    };
    document.head.append(script);
  }
}
phone.addEventListener('change', layoutStory);
layoutStory();
reduced.onchange = () => {
  layoutStory();
  if (reduced.matches) {
    stopFollow();
    clearCover();
    requestedPlay = autoPlay = false;
    video.pause();
  }
};

// Median times in milliseconds. Each pair is [warm, after 15 seconds idle].
const timings = JSON.parse(one('#timing-data').textContent);
const metrics = all('.metric button');
const idle = one('.settings input');
const tracks = all('.track i');
const readings = all('.reading strong');
const narrative = one('#speed .intro p');
let metric = 0;

// Stack the four readings in one grid cell so the longest one sets the
// height at the current width. Switching metrics never moves the controls.
const conditions = ['In back-to-back captures', 'After a 15-second pause'];
const readingsText = timings.flatMap(({values}, index) => conditions.map((condition, pause) => {
  const sentence = document.createElement('span');
  const action = index ? 'the image reached the clipboard' : 'the capture screen appeared';
  sentence.append(condition + ', ' + action + ' in ');
  values.forEach((pair,i) => {
    const number = document.createElement('strong');
    number.textContent = pair[pause] + ' ms';
    sentence.append(number, i ? ' with Snipping Tool.' : ' with Facet and ');
  });
  return sentence;
}));
narrative.replaceChildren(...readingsText);

function compare() {
  const {caption,limit,values} = timings[metric];
  const selected = metric * conditions.length + Number(idle.checked);
  readingsText.forEach((sentence,i) => sentence.style.visibility = i === selected ? 'visible' : 'hidden');
  one('.results p').textContent = caption;
  one('.axis').replaceChildren(...Array.from({length:5}, (_, i) => {
    const tick = document.createElement('span');
    tick.textContent = limit * i / 4 + (i === 4 ? ' ms' : '');
    return tick;
  }));
  tracks.forEach((line, i) => {
    for (const animation of line.getAnimations()) {
      if (animation.id === 'enter-bars') animation.cancel();
    }
    const time = values[i][Number(idle.checked)];
    readings[i].textContent = time + ' ms';
    line.style.transform = 'scaleX(' + time/limit + ')';
  });
}
metrics.forEach((button, index) => {
  button.onclick = () => {
    if (index === metric) return;
    metric = index;
    metrics.forEach(other => other.setAttribute('aria-pressed', button === other));
    compare();
  };
});
idle.onchange = compare;
compare();

// On desktop use the bottom padding to keep the download section steady.
// On phones a wrapped answer can be much taller than the section padding.
const faq = one('#faq');
const questions = one('.questions');
const summaries = all('.questions summary');
// An answer remains visible while folding away. Its links must leave the
// tab order immediately, including when a different question opens.
new MutationObserver(records => {
  for (const {target} of records) {
    const answer = target.querySelector('p');
    answer.inert = !target.open;
    if (target.open) continue;
    // Restore native find-in-page once the closing transition finishes.
    const animations = target.getAnimations({subtree:true});
    Promise.allSettled(animations.map(a => a.finished)).then(() => {
      // Only another fold can keep the answer inert. Hover may still be fading.
      const moving = target.getAnimations({subtree:true}).some(a => a.transitionProperty === 'grid-template-rows');
      if (!moving) answer.inert = false;
    });
  }
}).observe(questions, {subtree:true,attributes:true,attributeFilter:['open']});

function sizeQuestions() {
  if (compact.matches) return;
  const sample = document.createElement('div');
  sample.className = 'answer-measure';
  sample.inert = true;
  sample.append(...all('.questions details p').map(p => p.cloneNode(true)));
  questions.append(sample);
  const answer = Math.ceil(sample.getBoundingClientRect().height);
  const rows = summaries.reduce((height, el) => height + el.getBoundingClientRect().height, 1);
  sample.remove();
  faq.style.setProperty('--answer', answer + 'px');
  faq.style.setProperty('--rows', Math.ceil(rows) + 'px');
}
// Opening a panel changes the list height but leaves the summary sizes alone.
const questionSizes = new ResizeObserver(sizeQuestions);
summaries.forEach(summary => questionSizes.observe(summary));
document.fonts.ready.then(sizeQuestions);

const reveal = new IntersectionObserver(entries => {
  for (const {target, isIntersecting} of entries) {
    if (!isIntersecting) continue;
    reveal.unobserve(target);
    if (reduced.matches) continue;
    if (target.matches('.results')) {
      for (const line of tracks) {
        const animation = line.animate([{transform:'scaleX(0)'},{transform:line.style.transform}],
          {duration:520, easing:'ease-out'});
        animation.id = 'enter-bars';
      }
      continue;
    }
    const distance = target.matches('.key') ? -16 : 10;
    target.animate([{opacity:.7,transform:'translateY(' + distance + 'px)'},{opacity:1,transform:'none'}],
      {duration:420,easing:'ease-out'});
  }
}, {threshold:.1});
all('.showcase,.results,.key').forEach(element => reveal.observe(element));

// An explanation is a layer over the example. Opening it never changes the
// selection, moves the picture or sends focus to another part of the page.
function explain(section, pause) {
  const button = section.querySelector('.inspect');
  const panel = section.querySelector('.caption');
  const steps = panel.querySelectorAll(':scope > div > span');
  const next = panel.querySelector('button');
  function show(step) {
    section.dataset.step = step + 1;
    steps.forEach((text,i) => text.setAttribute('aria-hidden', i !== step));
    const count = (step + 1) + ' / ' + steps.length;
    next.querySelector('span').textContent = count;
    next.setAttribute('aria-label', count + (step ? ', previous step' : ', next step'));
  }
  function toggle(open) {
    if (open) {
      pause?.();
      show(0);
    } else {
      delete section.dataset.step;
      if (panel.contains(document.activeElement)) button.focus({preventScroll:true});
    }
    button.setAttribute('aria-expanded', open);
    panel.inert = !open;
  }
  // Some browsers leave focus on the page after a button click. Keep Escape
  // local to the explanation the visitor last touched.
  button.onclick = () => {
    button.focus({preventScroll:true});
    toggle(panel.inert);
  };
  next.onclick = () => {
    next.focus({preventScroll:true});
    show(Number(section.dataset.step) % steps.length);
  };
  section.addEventListener('keydown', event => {
    if (event.key === 'Escape' && !panel.inert) toggle(false);
  });
  return () => { if (!panel.inert) toggle(false); };
}

function parcelSlip(section) {
  const dismiss = explain(section);
  const slip = section.querySelector('.extract');
  const highlight = slip.querySelector('.picked');
  const output = section.querySelector('output');
  const selectAll = section.querySelector('.select-all');
  slip.tabIndex = 0;
  slip.setAttribute('role','group');
  slip.setAttribute('aria-label','Select text on the parcel slip');
  slip.setAttribute('aria-describedby','select-tip');
  // Facet's reading of pickup-slip.png. Each word has its original left, top,
  // right and bottom in the picture's 1080 by 520 coordinate space.
  const lines = [
    [["Parcel",59,53,205,92],["Locker",220,54,379,92],["14B,",390,54,481,98],["North",497,54,627,92],["Quay",639,53,759,104]],
    [["42",58,132,114,170],["Alderford",124,132,339,171],["Road,",353,133,479,176],["Portvale",496,132,686,171],["PV4",699,133,783,170],["2NT",795,132,888,170]],
    [["Tracking:",56,242,264,290],["AF-4082-9174-6620",278,241,785,280]],
    [["Pickup",59,322,211,371],["code:",222,322,348,360],["739",365,321,454,360],["418",470,321,560,360],["(Bay",579,316,678,371],["C3)",687,316,766,368]],
    [["Hold",59,430,160,469],["until",174,430,273,469],["14",287,431,334,468],["October,",345,430,541,474],["20:00",556,430,691,469]]
  ];
  const words = lines.flat();
  const last = words.length - 1;
  let anchor, focus, drag, chosen, slop;
  function box(layer, left, top, right, bottom) {
    const rect = document.createElementNS('http://www.w3.org/2000/svg', 'rect');
    for (const [key,value] of Object.entries({x:left,y:top,width:right-left,height:bottom-top,rx:4})) {
      rect.setAttribute(key, value);
    }
    slip.querySelector(layer).append(rect);
  }
  const cap = Math.max(...words.map(word => word[4] - word[2])) + 10;
  const band = 68;
  highlight.style.setProperty('--band', band / 1080 * 100 + 'cqi');
  const rows = lines.map((line,i) => {
    const top = Math.min(...line.map(word => word[2]));
    box('.lines', 45, top-6, line.at(-1)[3]+9, top-6+cap);
    for (const [,x,y,right,bottom] of line) box('.words', x, y, right, bottom);

    // The print advances 79.5 units per line, plus 30 at each horizontal rule.
    // Share each space equally. The pointer and the blue use the same edges.
    const mid = 76 + i*79.5 + Math.floor(i/2)*30;
    const edges = [46];
    for (let j = 1; j < line.length; j++) edges.push((line[j-1][3]+line[j][1])/2);
    edges.push(line.at(-1)[3]+10);
    const mark = document.createElement('span');
    mark.style.top = (mid-band/2) / 520 * 100 + '%';
    highlight.append(mark);
    const start = words.indexOf(line[0]);
    return {start,end:start+line.length-1,mid,edges,mark};
  });

  // Only the tint eases. A sliding edge would cross unselected ink. A quick
  // reversal picks up the opacity already on screen.
  function fade(row, show) {
    const {mark} = row;
    let from = show ? .5 : 1;
    if (row.fade && row.fade.playState !== 'finished') {
      from = Number(getComputedStyle(mark).opacity);
      row.fade.cancel();
    }
    if (show) {
      row.fade = mark.animate({opacity:[from,1]}, {duration:145,easing:'cubic-bezier(0,0,0,1)'});
    } else {
      const width = mark.style.width;
      row.fade = mark.animate({width:[width,width],opacity:[from,0]}, {duration:90,easing:'ease-out'});
    }
  }
  // A range includes both end words. -1 means the visitor cleared it.
  function select(a,b = a) {
    if (anchor === a && focus === b) return;
    const lo = Math.min(a,b), hi = Math.max(a,b);
    const animate = anchor !== undefined && !reduced.matches;
    const fresh = animate && (lo > Math.max(anchor,focus) || hi < Math.min(anchor,focus));
    anchor = a;
    focus = b;
    const text = [];
    for (const row of rows) {
      const {start,end,edges,mark} = row;
      const first = Math.max(start,lo), final = Math.min(end,hi);
      // Even a zero-width box can draw an outline in forced colours.
      mark.style.opacity = first <= final ? 1 : 0;
      if (first > final) {
        if (animate && mark.style.width) fade(row,false);
        mark.style.width = '';
        continue;
      }
      text.push(words.slice(first,final+1).map(word => word[0]).join(' '));
      const left = edges[first-start], right = edges[final-start+1];
      if (animate && (!mark.style.width || fresh)) fade(row,true);
      mark.style.left = left / 1080 * 100 + '%';
      mark.style.width = (right-left) / 1080 * 100 + '%';
    }
    if (fresh && text.length) {
      for (const effect of output.getAnimations()) effect.cancel();
      output.animate({opacity:[.75,1]}, {duration:125,easing:'ease-out'});
    }
    output.textContent = text.join('\n');
    const full = lo === 0 && hi === last;
    selectAll.firstElementChild.setAttribute('aria-hidden', full);
    selectAll.lastElementChild.setAttribute('aria-hidden', !full);
  }
  function hit(event) {
    const rect = slip.getBoundingClientRect();
    const x = (event.clientX - rect.left) / rect.width * 1080;
    const y = (event.clientY - rect.top) / rect.height * 520;
    // Choose the line first, even far into the margin of a short line.
    if (y < rows[0].mid-band/2) return {word:0,inside:false};
    if (y > rows.at(-1).mid+band/2) return {word:last,inside:false};
    const row = rows.find((r,i) => !rows[i+1] || y < (r.mid+rows[i+1].mid)/2);
    const {mid,start,end,edges} = row;
    const inside = Math.abs(y-mid) <= band/2 && x >= edges[0] && x <= edges.at(-1);
    let word = start;
    while (word < end && x >= edges[word-start+1]) word++;
    return {word,inside};
  }
  // WebKit can start a native range when a drag leaves the picture. Keep
  // the normal press so the browser still gives the slip keyboard focus.
  slip.onselectstart = event => event.preventDefault();
  slip.onpointerdown = event => {
    if (drag || event.button !== 0 || !event.isPrimary) return;
    dismiss();
    getSelection().removeAllRanges();
    const {word,inside} = hit(event);
    const extend = event.shiftKey && anchor >= 0;
    const from = extend ? anchor : word;
    const touch = event.pointerType === 'touch';
    // A finger rolls a little during a tap. A swipe that scrolls is cancelled instead.
    slop = touch ? 10 : 3;
    const marked = word >= Math.min(anchor,focus) && word <= Math.max(anchor,focus);
    // As in any text, a click only clears. A tap picks a word, and clears one already marked.
    const tap = extend ? [from,word] : touch && inside && !marked ? [word] : [-1];
    drag = {id:event.pointerId,anchor,focus,from,tap,x:event.clientX,y:event.clientY,tracking:false};
    slip.setPointerCapture(event.pointerId);
    // Wait for a tap or horizontal drag before changing anything on touch.
    if (!touch) select(...tap);
  };
  slip.onpointermove = slip.onpointerup = event => {
    if (drag?.id !== event.pointerId) return;
    const up = event.type === 'pointerup';
    const dx = Math.abs(event.clientX-drag.x), dy = Math.abs(event.clientY-drag.y);
    if (!drag.tracking && (Math.max(dx,dy) < slop || up && dy > dx)) {
      if (!up) return;
      select(...drag.tap);
    } else if (drag.tracking || event.pointerType !== 'touch' || dx >= dy) {
      drag.tracking = true;
      select(drag.from,hit(event).word);
    }
    if (up) drag = null;
  };
  slip.ondblclick = event => {
    const {word,inside} = hit(event);
    // Two quick taps have already picked the word and cleared it.
    if (inside && slop === 3) select(word);
  };
  slip.onlostpointercapture = slip.onpointercancel = event => {
    if (drag?.id !== event.pointerId) return;
    select(drag.anchor,drag.focus);
    drag = null;
  };
  reduced.addEventListener('change', () => {
    if (!reduced.matches) return;
    for (const row of rows) {
      row.fade?.cancel();
      row.fade = null;
    }
    for (const effect of output.getAnimations()) effect.cancel();
  });
  // A picture has no native range. Copy its words like one: they count from the
  // moment the slip is used until the visitor presses somewhere else.
  slip.onfocus = () => { chosen = true; };
  document.addEventListener('pointerdown', event => {
    chosen = slip.contains(event.target) || selectAll.contains(event.target);
  }, true);
  document.addEventListener('copy', event => {
    if (!chosen || !output.textContent || !getSelection().isCollapsed || !event.clipboardData) return;
    event.clipboardData.setData('text/plain',output.textContent);
    event.preventDefault();
  });
  slip.onkeydown = event => {
    if (event.altKey) return;
    const key = event.key;
    if ((event.ctrlKey || event.metaKey) && key === 'a') {
      select(0,last);
    } else if (event.ctrlKey || event.metaKey) return;
    else if (key === 'ArrowUp' || key === 'ArrowDown') {
      const row = rows.findLastIndex(r => r.start <= focus);
      const step = key === 'ArrowUp' ? -1 : 1;
      const {start,end} = rows[Math.max(0,Math.min(row+step,rows.length-1))];
      if (event.shiftKey && anchor >= 0) select(anchor,step < 0 ? start : end);
      else select(start,end);
    } else {
      const keys = {Home:0,End:last,ArrowLeft:Math.max(0,focus-1),ArrowRight:Math.min(last,focus+1)};
      if (!Object.hasOwn(keys,key)) return;
      select(event.shiftKey && anchor >= 0 ? anchor : keys[key],keys[key]);
    }
    getSelection().removeAllRanges();
    dismiss();
    event.preventDefault();
  };
  selectAll.onclick = () => {
    chosen = true;
    getSelection().removeAllRanges();
    dismiss();
    if (Math.abs(focus-anchor) === last) select(-1);
    else select(0,last);
  };
  const sizing = document.createElement('span');
  sizing.setAttribute('aria-hidden','true');
  sizing.textContent = lines.map(line => line.map(word => word[0]).join(' ')).join('\n');
  output.after(sizing);
  select(11,18);
}
parcelSlip(one('#text'));
