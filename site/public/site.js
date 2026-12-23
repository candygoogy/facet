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
let visible = false, autoPlay = !reduced.matches;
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
  requestAnimationFrame(() => matchNext(element));
  if (!next.readyState || video.seeking) return;
  if (video.paused) return matchStill();
  aimed = NaN;
  const now = performance.now(), length = next.duration;
  if (stage === 'load') {
    // Some players load no more than the first frame before they are started.
    if (next.paused) playNext();
    if (next.readyState < 3) return;
    giveUpAt = now + length * 1000 + 8000;
    next.pause();
    if (next.playbackRate !== 1) next.playbackRate = 1;
    next.currentTime = (video.currentTime + lead) % length;
    since = now;
    stage = 'seek';
    return;
  }
  // Too slow for a second video: the copy plays on alone.
  if (now > giveUpAt) return stopTrying();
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
  if (autoPlay && (visible || theater.open) && !document.hidden) startVideo();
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
  autoPlay = true;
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
  if (video.dataset.loaded) moveTo(seek.value / seek.max);
};
let frame;
function followPlayback() {
  progress();
  if (!video.paused && !reduced.matches) frame = requestAnimationFrame(followPlayback);
}
movie.onclick = () => {
  autoPlay = video.paused;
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
  dropNext();
  autoPlay = fullFailed = false;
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
    cancelAnimationFrame(frame);
    followPlayback();
  });
  handle('play', () => control(movie, 'pause', 'Pause demonstration'));
  handle('pause', () => {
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

for (const button of demos) {
  button.onclick = () => {
    if (currentDemo === button) return;
    coverVideo();
    currentDemo = button;
    fullFailed = false;
    for (const other of demos) other.setAttribute('aria-pressed', other === button);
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
};
new IntersectionObserver(entries => {
  // Reflow can move the player out and back in during one observer batch.
  visible = entries.at(-1).isIntersecting;
  if (visible && !reduced.matches) loadDemo();
  syncPlayback();
}).observe(player);
document.addEventListener('visibilitychange', syncPlayback);

function motion() {
  root.classList.toggle('motion', !reduced.matches);
  const first = one('nav a');
  first.href = reduced.matches ? '#top' : '#capture';
  first.textContent = reduced.matches ? 'Overview' : 'How it works';
  if (reduced.matches) {
    clearCover();
    autoPlay = false;
    video.pause();
  }
}
reduced.onchange = motion;
motion();

// Median times in milliseconds. Each pair is [warm, after 15 seconds idle].
const timings = JSON.parse(one('#timing-data').textContent);
const metrics = all('.metric button');
const idle = one('.settings input');
const tracks = all('.track i');
const readings = all('.reading strong');
const narrative = one('#speed .intro p');
let metric = 0;

function compare() {
  const {caption,limit,values} = timings[metric];
  const condition = idle.checked ? 'After a 15-second pause' : 'In warm runs';
  const action = metric ? 'the image reached the clipboard' : 'the capture screen appeared';
  const times = values.map(pair => pair[Number(idle.checked)] + ' ms');
  narrative.replaceChildren(condition + ', ' + action + ' in ');
  times.forEach((time,i) => {
    const number = document.createElement('strong');
    number.textContent = time;
    narrative.append(number, i ? ' with Snipping Tool.' : ' with Facet and ');
  });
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
    readings[i].textContent = times[i];
    line.style.transform = 'scaleX(' + values[i][Number(idle.checked)]/limit + ')';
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

// Only one answer can be open. Measure the paragraphs in a single grid cell
// at the real column width, using the bottom padding for the space they need.
const faq = one('#faq');
const questions = one('.questions');
const summaries = all('.questions summary');
function sizeQuestions() {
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
