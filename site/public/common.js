const one = selector => document.querySelector(selector);
const all = selector => [...document.querySelectorAll(selector)];
const root = document.documentElement;
const reduced = matchMedia('(prefers-reduced-motion: reduce)');
const phone = matchMedia('(pointer:coarse) and ((max-width:600px) or (max-height:500px))');
const compact = matchMedia('(max-width: 900px)');
const header = one('header');
const menu = one('#menu');
const theme = one('#theme');
const choices = ['system','light','dark'];
const systemDark = matchMedia('(prefers-color-scheme: dark)');

function setMenu(open) {
  if (header.classList.contains('open') === open) return;
  header.classList.toggle('open', open);
  menu.setAttribute('aria-expanded', open);
  menu.setAttribute('aria-label', open ? 'Close navigation' : 'Open navigation');
}
menu.onclick = event => {
  const open = !header.classList.contains('open');
  setMenu(open);
  if (open && event.detail === 0) one('nav a').focus({preventScroll:true});
};
document.addEventListener('click', event => {
  if (!menu.contains(event.target)) setMenu(false);
});
document.addEventListener('keydown', event => {
  if (event.key === 'Escape') theme.classList.add('hide-hint');
  if (event.key === 'Escape' && header.classList.contains('open')) {
    setMenu(false);
    menu.focus();
  }
});
header.addEventListener('focusout', event => {
  if (!header.contains(event.relatedTarget) && event.relatedTarget) setMenu(false);
});
header.addEventListener('wheel', event => {
  if (header.classList.contains('open') && !event.target.closest('nav')) event.preventDefault();
}, {passive:false});
compact.onchange = () => {
  if (!compact.matches) setMenu(false);
};

for (const type of ['pointerenter','focus']) {
  theme.addEventListener(type, () => theme.classList.remove('hide-hint'));
}

// A hover transition on top of the palette would chase each intermediate colour.
for (const type of ['transitionrun','transitionend','transitioncancel']) {
  root.addEventListener(type, event => {
    if (event.target === root && event.propertyName === '--bg')
      root.classList.toggle('changing-theme', type === 'transitionrun');
  });
}

function applyTheme(mode) {
  const appearance = mode === 'system' ? (systemDark.matches ? 'dark' : 'light') : mode;
  root.dataset.choice = mode;
  root.dataset.theme = appearance;
  const next = choices[(choices.indexOf(mode) + 1) % choices.length];
  const label = value => value[0].toUpperCase() + value.slice(1);
  one('#theme .hint span:first-child').textContent = label(mode);
  one('#theme .hint span:last-child').textContent = label(next);
  theme.setAttribute('aria-label', label(mode) + ' theme. Switch to ' + next);
}
function chooseTheme(mode) {
  applyTheme(mode);
  try { localStorage.setItem('facet-theme', mode); } catch {}
}
theme.onclick = () => chooseTheme(choices[(choices.indexOf(root.dataset.choice) + 1) % choices.length]);
systemDark.addEventListener('change', () => {
  if (root.dataset.choice === 'system') applyTheme('system');
});
addEventListener('storage', event => {
  if (event.key === 'facet-theme') applyTheme(choices.includes(event.newValue) ? event.newValue : 'system');
});
addEventListener('pageshow', event => {
  if (!event.persisted) return;
  let mode = root.dataset.choice;
  try { mode = localStorage.getItem('facet-theme'); } catch {}
  applyTheme(choices.includes(mode) ? mode : 'system');
});
applyTheme(root.dataset.choice);

function setOverviewLink() {
  const page = one('.method') ? 'index.html' : '';
  const overview = phone.matches || reduced.matches || root.classList.contains('story-failed');
  one('nav a').href = page + (overview ? '#top' : '#capture');
}
reduced.addEventListener('change', setOverviewLink);
phone.addEventListener('change', setOverviewLink);
setOverviewLink();

const navigation = all('nav a');
const nav = one('nav');
const sections = all('main:not(.method) > section');
let activeSection;
let destination;
let sectionStarts = [];
let underlines = [];

function moveUnderline() {
  const position = underlines[sections.indexOf(activeSection)];
  if (!position) return;
  nav.style.setProperty('--start', position.start + 'px');
  nav.style.setProperty('--length', position.length + 'px');
}

function highlight(section) {
  if (section === activeSection) return;
  activeSection = section;
  navigation.forEach((link, index) => {
    if (section && sections[index] === section) link.setAttribute('aria-current', 'location');
    else link.removeAttribute('aria-current');
  });
  moveUnderline();
}

function updateHeader() {
  header.classList.toggle('scrolled', scrollY > 24);
  if (!sections.length) return;
  const current = sections[sectionStarts.findLastIndex(top => top <= scrollY)];
  if (current === destination) destination = null;
  highlight(destination || current);
}

function resumeTracking() {
  if (!destination) return;
  destination = null;
  updateHeader();
}

if (sections.length) {
  // Keep scroll handling free of layout reads. Font loading can resize the labels.
  const labels = new ResizeObserver(() => {
    if (compact.matches) return;
    const origin = nav.getBoundingClientRect().left;
    underlines = navigation.map(link => {
      const box = link.getBoundingClientRect();
      return box.width ? {start:box.left - origin, length:box.width} : null;
    });
    moveUnderline();
  });
  labels.observe(nav);
  for (const link of navigation) labels.observe(link);
  // Measure only when layout changes, including FAQ and demo expansion.
  // Scroll events only compare numbers, even while the model is moving.
  const intro = one('.stage');
  // A navigation item can span both the player and the parcel slip.
  // Cache local reading positions separately, without measuring on scroll.
  const landmarks = all('main > section, #text, .questions details, footer');
  let wasPhone = phone.matches, previousTops, lastY = scrollY;
  let measuredWidth = innerWidth, measuredHeight = innerHeight;
  // WebKit can clamp the scroll position to the new document bottom and
  // dispatch scroll before resize. Keep the position from the old layout.
  addEventListener('scroll', () => {
    if (innerWidth === measuredWidth && innerHeight === measuredHeight) lastY = scrollY;
  }, {passive:true});
  function measureSections() {
    const threshold = Math.max(header.offsetHeight + 1, innerHeight * .35);
    sectionStarts = sections.map(section => section.getBoundingClientRect().top + scrollY - threshold);
    // On tall displays the download section can stop below the threshold.
    const bottom = root.scrollHeight - innerHeight;
    if (bottom > 0) sectionStarts[sections.length - 1] = Math.min(sectionStarts.at(-1), bottom - 1);
    const shortIntro = getComputedStyle(intro).position === 'static';
    const tops = landmarks.map(el => el.getBoundingClientRect().top + scrollY - header.offsetHeight);
    // Keep the same line below the header across the change in intro height.
    // The old position may now lie beyond the end of the shorter page.
    if (previousTops && wasPhone !== shortIntro && lastY > 0 &&
        (Math.abs(scrollY-lastY) <= 1 || lastY > bottom)) {
      const i = previousTops.findLastIndex(top => top <= lastY + 1);
      // A native anchor jump can round a fractional pixel in either direction.
      const offset = lastY - previousTops[i];
      const top = i > 0 ? tops[i] + (Math.abs(offset) <= 1 ? 0 : offset) : 0;
      scrollTo({top:Math.round(top),behavior:'instant'});
    }
    measuredWidth = innerWidth;
    measuredHeight = innerHeight;
    previousTops = tops;
    lastY = scrollY;
    wasPhone = shortIntro;
    updateHeader();
  }
  const layout = new ResizeObserver(measureSections);
  for (const section of sections) layout.observe(section);
  layout.observe(header);
  addEventListener('resize', measureSections);
  measureSections();

  // Native anchor scrolling owns position and history. Show the requested section
  // immediately instead of highlighting every link along the way.
  document.addEventListener('click', event => {
    if (event.defaultPrevented || event.button || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    const link = event.target.closest('a[href^="#"]');
    if (!link || link.target || link.hasAttribute('download')) return;
    const target = document.getElementById(link.hash.slice(1));
    if (!target) return;
    destination = target.id === 'top' ? sections[0] : target.closest('section');
    updateHeader();
  });
  // A second anchor can retarget a scroll without briefly restoring the old link.
  addEventListener('pointerdown', event => {
    if (!event.target.closest('a[href^="#"]')) resumeTracking();
  }, {passive:true});
  for (const type of ['wheel', 'touchmove']) {
    addEventListener(type, resumeTracking, {passive:true});
  }
  addEventListener('keydown', event => {
    if (['ArrowDown','ArrowUp','PageDown','PageUp','Home','End',' '].includes(event.key)) resumeTracking();
  });
  addEventListener('scrollend', resumeTracking);
}
addEventListener('scroll', updateHeader, {passive:true});
updateHeader();

// Keep keyboard focus clear of the fixed header, including tall targets
// when traversing upwards in Firefox with reduced motion.
document.addEventListener('focusin', event => {
  const el = event.target;
  if (!(el instanceof Element) || el.closest('header,.skip,dialog,.rail') ||
      !el.matches(':focus-visible')) return;
  requestAnimationFrame(() => {
    if (document.activeElement !== el || !el.matches(':focus-visible')) return;
    const top = header.getBoundingClientRect().bottom;
    const box = el.getBoundingClientRect();
    const margin = Math.min(12, Math.max(0, (innerHeight - top - box.height) / 2));
    if (box.top < top) {
      scrollBy({top: box.top - top - margin, behavior: 'instant'});
    } else if (box.bottom > innerHeight && box.height <= innerHeight - top) {
      scrollBy({top: box.bottom - innerHeight + margin, behavior: 'instant'});
    }
  });
});

// Keep the first view and touch devices free of the text selection script.
const selectionPointer = matchMedia('(hover:hover) and (pointer:fine) and (forced-colors:none)');
addEventListener('load', () => {
  const later = window.requestIdleCallback || (fn => setTimeout(fn, 0));
  function loadSelection() {
    if (!selectionPointer.matches) {
      selectionPointer.addEventListener('change', loadSelection, {once:true});
      return;
    }
    const script = document.createElement('script');
    script.src = 'selection.js';
    script.fetchPriority = 'low';
    document.head.append(script);
  }
  later(loadSelection);
});
