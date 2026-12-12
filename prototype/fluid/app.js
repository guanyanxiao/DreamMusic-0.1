/* 梦之音乐 · Fluid 原型交互
   原则：所有动画/计时都在「播放中」才运行，暂停即停，不常驻。 */

const $ = (s, r = document) => r.querySelector(s);

const state = {
  playing: true,
  duration: 185, // 3:05
  current: 4,
  volume: 0.8,
  view: 'home',
};

const els = {
  body: document.body,
  play: $('#btnPlay'),
  seek: $('#seek'),
  played: $('#seekPlayed'),
  timeNow: $('#timeNow'),
  timeEnd: $('#timeEnd'),
  ctaRemain: $('#ctaRemain'),
  wave: $('#wave'),
  volBar: $('#volBar'),
  volFill: $('#volFill'),
  volNum: $('#volNum'),
  npTitle: $('#npTitle'),
  npArtist: $('#npArtist'),
  cta: $('#btnContinue'),
};

const fmt = (s) => {
  s = Math.max(0, Math.floor(s));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
};

/* ---------- 进度波浪 ---------- */
function drawWave() {
  const c = els.wave;
  const rect = c.getBoundingClientRect();
  if (!rect.width) return;
  const dpr = window.devicePixelRatio || 1;
  c.width = Math.round(rect.width * dpr);
  c.height = Math.round(rect.height * dpr);
  const ctx = c.getContext('2d');
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, rect.width, rect.height);

  const h = rect.height;
  const mid = h / 2;
  const css = getComputedStyle(document.documentElement);
  const accent = css.getPropertyValue('--accent').trim() || '#00d492';
  const idle = css.getPropertyValue('--ink-3').trim() || '#8e8b83';
  const ratio = state.current / state.duration;
  const playedW = rect.width * ratio;

  // 未播放：一条直线
  ctx.strokeStyle = idle;
  ctx.globalAlpha = 0.35;
  ctx.lineWidth = 1.4;
  ctx.beginPath();
  ctx.moveTo(playedW, mid);
  ctx.lineTo(rect.width, mid);
  ctx.stroke();
  ctx.globalAlpha = 1;

  // 已播放：一条正弦波，振幅随音量/播放状态轻微呼吸
  const amp = state.playing ? 4.2 : 2.2;
  ctx.save();
  ctx.beginPath();
  ctx.rect(0, 0, playedW, h);
  ctx.clip();
  ctx.strokeStyle = accent;
  ctx.lineWidth = 2.2;
  ctx.lineJoin = 'round';
  ctx.beginPath();
  for (let x = 0; x <= playedW; x += 2) {
    const y = mid + Math.sin((x / 26) * Math.PI) * amp;
    x === 0 ? ctx.moveTo(x, y) : ctx.lineTo(x, y);
  }
  ctx.stroke();
  ctx.restore();
}

/* ---------- 渲染 ---------- */
function render() {
  const ratio = Math.min(1, state.current / state.duration);
  els.played.style.width = `${ratio * 100}%`;
  els.timeNow.textContent = fmt(state.current);
  els.timeEnd.textContent = fmt(state.duration);
  els.ctaRemain.textContent = `剩余 ${fmt(state.duration - state.current)}`;
  drawWave();
}

/* ---------- 计时：仅播放中运行 ---------- */
let rafId = null;
let lastTs = 0;

function tick(ts) {
  if (!state.playing) { rafId = null; return; }
  if (!lastTs) lastTs = ts;
  const dt = (ts - lastTs) / 1000;
  lastTs = ts;
  state.current = Math.min(state.duration, state.current + dt);
  if (state.current >= state.duration) { state.current = 0; }
  render();
  rafId = requestAnimationFrame(tick);
}

function setPlaying(on) {
  state.playing = on;
  els.body.classList.toggle('is-playing', on);
  if (on) {
    lastTs = 0;
    if (!rafId) rafId = requestAnimationFrame(tick);
  } else if (rafId) {
    cancelAnimationFrame(rafId);
    rafId = null;
  }
  render();
}

/* ---------- 事件 ---------- */
els.play.addEventListener('click', () => setPlaying(!state.playing));
els.cta.addEventListener('click', () => setPlaying(!state.playing));

function seekTo(clientX) {
  const r = els.seek.getBoundingClientRect();
  const ratio = Math.min(1, Math.max(0, (clientX - r.left) / r.width));
  state.current = ratio * state.duration;
  render();
}

let dragging = false;
els.seek.addEventListener('pointerdown', (e) => {
  dragging = true;
  els.seek.setPointerCapture(e.pointerId);
  seekTo(e.clientX);
});
els.seek.addEventListener('pointermove', (e) => { if (dragging) seekTo(e.clientX); });
els.seek.addEventListener('pointerup', () => { dragging = false; });

els.volBar.addEventListener('pointerdown', (e) => {
  const r = els.volBar.getBoundingClientRect();
  state.volume = Math.min(1, Math.max(0, (e.clientX - r.left) / r.width));
  els.volFill.style.width = `${state.volume * 100}%`;
  els.volNum.textContent = `${Math.round(state.volume * 100)}%`;
});

$('#btnLike').addEventListener('click', (e) => e.currentTarget.classList.toggle('is-on'));

/* 队列：点击换曲（演示数据） */
$('#queueList').addEventListener('click', (e) => {
  const row = e.target.closest('.qrow');
  if (!row) return;
  els.npTitle.textContent = row.dataset.title;
  els.npArtist.textContent = row.dataset.artist;
  const [m, s] = row.dataset.time.split(':').map(Number);
  state.duration = m * 60 + s;
  state.current = 0;
  setPlaying(true);
  document.querySelectorAll('.qrow').forEach((r) => r.classList.remove('is-current'));
  row.classList.add('is-current');
});

/* 导航切换 */
const railNav = $('#railNav');
railNav.addEventListener('click', (e) => {
  const tile = e.target.closest('.tile');
  if (!tile) return;
  railNav.querySelectorAll('.tile').forEach((t) => t.classList.remove('is-active'));
  tile.classList.add('is-active');
  const view = tile.dataset.view;
  state.view = view;
  const home = $('#pageHome');
  const other = $('#pageOther');
  if (view === 'home') {
    home.hidden = false; other.hidden = true;
  } else {
    home.hidden = true; other.hidden = false;
    const names = { radio: '电台', podcast: '播客', settings: '设置' };
    $('#phTitle').textContent = names[view] || view;
  }
});

/* 问候语随时段 */
(function greeting() {
  const h = new Date().getHours();
  const word = h < 5 ? '凌晨好' : h < 11 ? '早上好' : h < 13 ? '中午好' : h < 18 ? '下午好' : h < 23 ? '晚上好' : '夜深了';
  $('#greetingWord').textContent = word;
})();

/* 键盘：空格播放/暂停 */
window.addEventListener('keydown', (e) => {
  if (e.code === 'Space' && document.activeElement.tagName !== 'INPUT') {
    e.preventDefault();
    setPlaying(!state.playing);
  }
});

window.addEventListener('resize', drawWave);

render();
setPlaying(true);