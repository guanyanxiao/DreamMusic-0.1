/* 梦之音乐 · WebView2 宿主页面
   JS → C#：postMessage({cmd,...})
   C# → JS：message 事件（state / track / queue / pos / error）
   浏览器里单独打开时没有宿主，自动降级为演示模式。 */

const $ = (s, r = document) => r.querySelector(s);
const $$ = (s, r = document) => [...r.querySelectorAll(s)];

const host = window.chrome?.webview ?? null;
const send = (cmd, payload = {}) => host?.postMessage({ cmd, ...payload });
/* np-lyrics.js 是独立脚本，它只认 window.send，这里必须放出去 */
window.send = send;

let currentView = 'home';
let currentSearch = '';

const state = {
  library: [],
  items: [],
  index: -1,
  playing: false,
  positionMs: 0,
  durationMs: 0,
  volume: 80,
  track: null,
  cover: null,
  /* 听歌统计：宿主 stats.json 的一份快照，进「听歌统计」和首页那行字都用它 */
  stats: null,
  rate: 1,
  /* 音频时钟：clockBase 是宿主上一帧报来的真实位置，clockAt 是那帧对应的墙钟。
     两帧之间按墙钟插值，新帧一到就整块替换——不做平滑，平滑本身就是"慢半拍"的来源。 */
  clockBase: 0,
  clockAt: 0,
  /* 回执号：每真提交一次跳转就 +1，原样带给宿主；宿主重建完输出链后把同一个号放回每一条
     位置帧里。前端只认"号等于我最后发出去的那个"——相等就说明这段位置是从落点起算的。
     宿主自己切歌/变速不会改这个号，所以永远只比较相等，不存在"谁的数字更大"。 */
  sid: 0,
  ackedSid: 0,
};

/* 当前播放位置：两次宿主推送之间按墙钟和倍速往前推，否则歌词永远停在上一帧。
   宿主每 50ms 报一次真实位置，误差小不动（避免抖动），中等误差平滑拉平，
   大误差（跳转/变速）直接重锚。暂停、拖动时用宿主给的这一帧，不做推算。 */
window.DMClockApply = function (posMs) {
  state.clockBase = posMs;
  state.clockAt = performance.now();
};

window.DMPosMs = function () {
  var s = (typeof state === 'object' && state) ? state : null;
  if (!s) return 0;
  if (dragging || npDragging) return s.positionMs;   // 手指在进度条上：跟手，不推算
  /* 已经发出跳转、宿主还没回执：时钟钉在落点不动。声音还没从落点出来，
     这时候按墙钟往前推，歌词就跑到声音前面去了。 */
  if (s.ackedSid < s.sid) return s.clockBase;
  var now = performance.now();
  if (!s.playing || !s.clockAt) return s.clockBase;
  var rate = s.rate > 0.01 ? s.rate : 1;
  /* 推算最多走 300ms。宿主正常每 20~30ms 一帧，这个上限平时永远碰不到；
     但一旦宿主卡住（切歌装载、声卡没起来、tick 停了），没有上限的话歌词会顺着墙钟
     一路跑下去，越跑越远——"声音早停了歌词还在唱"就是这么来的。撞上限就冻住等下一帧。 */
  var age = now - s.clockAt;
  if (age > 300) age = 300;
  var t = s.clockBase + age * rate;
  if (t < 0) t = 0;
  if (s.durationMs && t > s.durationMs) t = s.durationMs;
  return t;
};

/* 跳转后的统一锚定：视图先摆到落点（酷狗也是先到位），时钟钉在这儿等宿主回执。
   preview = 进度条拖动中的纯预览：不推进回执号、也不发给宿主，松手才真提交一次。
   旧做法是靠 240ms/30ms/400ms/1500ms 这几个毫秒窗口去猜"声音出来了没有"，重建耗时
   每次 100~400ms 不等，猜早猜晚都错；现在只认宿主回执，一次都不用猜。 */
function armSeek(ms, preview) {
  var s = state;
  s.positionMs = ms;
  s.clockBase = ms;
  s.clockAt = performance.now();
  /* 暂停时帧循环已停：拖动预览也要立刻让歌词跟到落点 */
  try { if (window.DMFrameWake) window.DMFrameWake(); } catch (e) {}
  if (preview) return;
  s.sid++;
  /* 暂停态没有声音要对齐，落点就是真相，不必等回执 */
  if (!s.playing) s.ackedSid = s.sid;
}

/* 统一跳转入口：两条进度条和三处歌词行点击都走这里。
   flush = true 让宿主扔掉缓冲里跳转前的旧声音、重建输出链。 */
window.DMSeekMs = function (ms, flush) {
  if (!(ms >= 0)) return;
  armSeek(ms);
  send('seek', { value: Math.round(ms), flush: !!flush, sid: state.sid });
};

/* 歌词偏移校准：全局一份，单曲可按文件路径覆盖；正数延后、负数提前。
   存 localStorage，三个歌词面板与设置页都读这里；每次改动同步给宿主，
   桌面歌词窗口（C# 独立窗口）加同一份偏移。 */
const LYRIC_OFF_KEY = 'dm.lyricoff';
const LYRIC_OFF_MAP_KEY = 'dm.lyricoff.map';
const LYRIC_OFF_MIN = -500;
const LYRIC_OFF_MAX = 500;
const LYRIC_OFF_STEP = 50;

function lyricTrackPath() {
  var t = state.track;
  return (t && (t.path || t.file)) || '';
}
function lyricGlobalOff() {
  return Number(localStorage.getItem(LYRIC_OFF_KEY)) || 0;
}
function readOffMap() {
  try { return JSON.parse(localStorage.getItem(LYRIC_OFF_MAP_KEY) || '{}'); }
  catch { return {}; }
}
window.DMLyricOffValue = function () {
  var path = lyricTrackPath();
  if (path) {
    var map = readOffMap();
    if (map[path] !== undefined) return Number(map[path]) || 0;
  }
  return lyricGlobalOff();
};
window.DMLyricMs = function () { return window.DMPosMs() + window.DMLyricOffValue(); };

function syncLyricOffset() {
  send('lyricOffset', { value: window.DMLyricOffValue() });
}
window.DMLyricOff = {
  step: LYRIC_OFF_STEP,
  values: function () {
    var path = lyricTrackPath();
    var track = 0, hasTrack = false;
    if (path) {
      var map = readOffMap();
      if (map[path] !== undefined) { track = Number(map[path]) || 0; hasTrack = true; }
    }
    return { global: lyricGlobalOff(), track: track, hasTrack: hasTrack, path: path };
  },
  addGlobal: function (d) {
    localStorage.setItem(LYRIC_OFF_KEY, String(
      Math.max(LYRIC_OFF_MIN, Math.min(LYRIC_OFF_MAX, lyricGlobalOff() + d))));
    syncLyricOffset();
  },
  addTrack: function (d) {
    var path = lyricTrackPath();
    if (!path) return;
    var map = readOffMap();
    var cur = map[path] !== undefined ? Number(map[path]) || 0 : 0;
    map[path] = Math.max(LYRIC_OFF_MIN, Math.min(LYRIC_OFF_MAX, cur + d));
    localStorage.setItem(LYRIC_OFF_MAP_KEY, JSON.stringify(map));
    syncLyricOffset();
  },
  resetTrack: function () {
    var path = lyricTrackPath();
    if (!path) return;
    var map = readOffMap();
    delete map[path];
    localStorage.setItem(LYRIC_OFF_MAP_KEY, JSON.stringify(map));
    syncLyricOffset();
  }
};

const el = {
  body: document.body,
  heroTitle: $('#heroTitle'),
  heroSub: $('#heroSub'),
  heroCover: $('#heroCover'),
  heroTiles: $('#heroTiles'),
  kicker: $('#kicker'),
  meta: $('#metaStats'),
  metaDate: $('#metaDate'),
  metaStats: $('#metaStats'),
  ctaLabel: $('#ctaLabel'),
  ctaRemain: $('#ctaRemain'),
  queue: $('#queueList'),
  queueTitle: $('#queueTitle'),
  npTitle: $('#npTitle'),
  npArtist: $('#npArtist'),
  npCover: $('#npCover'),
  npBadge: $('#npBadge'),
  seek: $('#seek'),
  seekTrack: $('.player__seek-track'),
  snake: $('#seekSnake'),
  npSnake: $('#npSeekSnake'),
  played: $('#seekPlayed'),
  wave: $('#wave'),
  timeNow: $('#timeNow'),
  timeEnd: $('#timeEnd'),
  volBar: $('#volBar'),
  volFill: $('#volFill'),
  volNum: $('#volNum'),
  statusChip: $('#statusChip'),
  statusSpec: $('#statusSpec'),
  outRate: $('#outRate'),
  btnAudioInfo: $('#btnAudioInfo'),
  infoPop: $('#infoPop'),
  infoPopClose: $('#infoPopClose'),
};

const fmt = (ms) => {
  const s = Math.max(0, Math.floor(ms / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
};

/* ---------------- 封面与取色 ---------------- */

/* ---------------- 列表封面按需加载 ----------------
   两套下标各有各的坑：队列面板用「队列位置」，列表/推荐用「曲库位置」，
   队列一排序两者就不重合，所以缓存键和请求都带上前缀分开存。 */
const COVER_MAX = 600;
const coverCache = new Map();
const coverPendingAt = new Map();
let coverObserver = null;

const ckeyQ = (i) => 'q' + i;
const ckeyL = (i) => 'l' + i;
// 推荐卡、详情面板这种大尺寸位置单独存一份 480px，别跟列表 96px 小图抢同一个键
const ckeyBig = (i) => 'B' + i;

// 缓存只增不减的话，翻完整个曲库就攒下一堆用不到的缩略图，超量就按插入顺序丢最旧的
function putCover(key, src) {
  coverCache.set(key, src);
  while (coverCache.size > COVER_MAX) {
    const oldest = coverCache.keys().next().value;
    coverCache.delete(oldest);
  }
}

function applyRowCover(key) {
  const src = coverCache.get(key);
  if (!src) return;
  if (key[0] === 'l') {
    const index = key.slice(1);
    document.querySelectorAll(`.lrow[data-index="${index}"] .lrow__cover`).forEach((n) => {
      n.style.backgroundImage = `url("${src}")`;
      n.classList.remove('lrow__cover--empty');
    });
    // 首页小图里由曲库补位的那几张，拿的是曲库下标
    document.querySelectorAll(`.mini[data-lib="${index}"]`).forEach((n) => {
      n.style.backgroundImage = `url("${src}")`;
      n.classList.remove('mini--ph');
    });
    return;
  }
  const index = key.slice(1);
  document.querySelectorAll(`.qrow[data-index="${index}"] .qrow__cover`).forEach((n) => {
    n.style.backgroundImage = `url("${src}")`;
    n.classList.remove('qrow__cover--empty');
  });
  document.querySelectorAll(`.mini[data-index="${index}"]`).forEach((n) => {
    n.style.backgroundImage = `url("${src}")`;
    // 之前挂的是 logo 占位样式，真封面到手就得把它摘掉，否则被 64% 的 background-size 缩成小图
    n.classList.remove('mini--ph');
  });
}

/* 曲目列表的封面：渲染完先把缓存里有的贴上，没有的交给滚动观察器按需取 */
function paintListCovers(scope) {
  scope.querySelectorAll('.lrow[data-index]').forEach((li) => {
    const idx = Number(li.dataset.index);
    const node = li.querySelector('.lrow__cover');
    if (!node) return;
    const src = coverCache.get(ckeyL(idx));
    if (src) {
      node.style.backgroundImage = `url("${src}")`;
      node.classList.remove('lrow__cover--empty');
      return;
    }
    if (Number.isFinite(idx)) ensureCoverObserver().observe(li);
  });
}

function ensureCoverObserver() {
  if (coverObserver) return coverObserver;
  coverObserver = new IntersectionObserver((entries) => {
    entries.forEach((en) => {
      if (!en.isIntersecting) return;
      const row = en.target;
      coverObserver.unobserve(row);
      const idx = Number(row.dataset.index);
      if (!Number.isFinite(idx)) return;
      /* 两套下标别串味：.lrow 的 data-index 是曲库位置，.qrow 的 data-index 是队列位置。
         以前这里一律按曲库去要，队列行拿到的是「曲库第 N 首」的封面，
         回包又被 applyRowCover 贴到 .lrow 上，队列行就永远留着 logo 占位。 */
      needCover(idx, row.classList.contains('lrow'));
    });
  }, { rootMargin: '200px 0px' });
  return coverObserver;
}

function setCover(node, dataUri) {
  node.style.backgroundImage = dataUri
    ? `linear-gradient(180deg, rgb(0 0 0 / .06), rgb(0 0 0 / .32)), url("${dataUri}")`
    : '';
  node.classList.toggle('cover--empty', !dataUri);
}

let lastCover = null;
function applyCoverArt(dataUri) {
  lastCover = dataUri;
  state.cover = dataUri || null;
  try { if (window.DMVisual && DMVisual.setCover) DMVisual.setCover(state.cover); } catch (e) {}
  // 这首歌没封面：别拿上一首的颜色继续顶着，立刻退回主题色
  if (!dataUri) {
    coverAccent = null;
    applyCoverAccent();
  }
  setCover(el.heroCover, dataUri);
  setCover(el.npCover, dataUri);

  // 队列里正在播放那一行的封面（PushQueue 不下发封面，用当前曲封面补上）
  if (dataUri) {
    const curRow = document.querySelector('.qrow.is-current .qrow__cover');
    if (curRow) curRow.style.backgroundImage = `url("${dataUri}")`;
  }

  // 叠放小封面：当前曲在最左（带描边），后面跟接下来几首。
  // 有封面的直接用，没有的先占位再向后端要一张。
  el.heroTiles.innerHTML = '';
  const total = state.items.length;
  const anchor = state.index >= 0 ? state.index : 0;
  const picks = [];
  const seen = new Set();
  const sigOf = (t) => `${t?.title || ''}|${t?.artist || ''}`;
  for (let k = 0; k < 5 && k < total; k++) {
    const idx = (anchor + k) % total;
    picks.push({ item: state.items[idx], idx });
    seen.add(sigOf(state.items[idx]));
  }
  /* 队列只有两三首时，这条小图会短一截（看着像"5 张变 4 张"）。
     不够 5 张就从曲库里补，跳过已经在队列里的那几首，保证永远是 5 张。 */
  if (picks.length < 5) {
    const L = lib();
    for (let i = 0; i < L.length && picks.length < 5; i++) {
      const it = L[i];
      const sig = sigOf(it);
      if (seen.has(sig)) continue;
      seen.add(sig);
      picks.push({ item: it, idx: i, libIdx: i });
    }
  }
  picks.forEach(({ item, idx, libIdx }, i) => {
    const b = document.createElement('button');
    b.className = 'mini cover' + (i === 0 ? ' mini--active' : '');
    const fromLib = libIdx != null;
    const tileCover = item.cover
      || item.thumb
      || (fromLib ? coverCache.get(ckeyL(libIdx))
                  : (idx === state.index ? dataUri : coverCache.get(ckeyQ(idx))));
    if (tileCover) {
      b.style.backgroundImage = `url("${tileCover}")`;
    } else {
      // 没封面 / 还没取到：先用应用 logo 顶着，别拿一坨渐变糊过去
      b.classList.add('mini--ph');
      needCover(fromLib ? libIdx : idx, fromLib);
    }
    b.title = item.title;
    /* 曲库补位的那几张只是陪衬，点了会播错歌，所以只挂标记给封面回包认，不参与点击选歌 */
    if (fromLib) b.dataset.lib = String(libIdx);
    else b.dataset.index = String(idx);
    el.heroTiles.appendChild(b);
  });

  if (dataUri) extractAccent(dataUri);
}

/** 从封面取主色：缩小到 24×24 后按饱和度/亮度加权，取最亮眼的一簇。 */
function extractAccent(dataUri) {
  const img = new Image();
  img.onload = () => {
    const n = 24;
    const c = document.createElement('canvas');
    c.width = n; c.height = n;
    const ctx = c.getContext('2d');
    ctx.drawImage(img, 0, 0, n, n);
    let data;
    try { data = ctx.getImageData(0, 0, n, n).data; } catch { return; }

    let best = null, bestScore = -1;
    for (let i = 0; i < data.length; i += 4) {
      const r = data[i], g = data[i + 1], b = data[i + 2];
      const max = Math.max(r, g, b), min = Math.min(r, g, b);
      const sat = max === 0 ? 0 : (max - min) / max;
      const lum = (0.2126 * r + 0.7152 * g + 0.0722 * b) / 255;
      const score = sat * 1.4 + (1 - Math.abs(lum - 0.62)) * 0.6;
      if (score > bestScore) { bestScore = score; best = [r, g, b]; }
    }
    if (!best) return;

    // 统一换算到 HSL 再限幅：保证主色在暗底上"能当按钮底色、也能当文字"，
    // 否则深色封面会取出接近黑的主色，整套界面直接塌掉。
    const [r, g, b] = best;
    let [h, s, l] = rgbToHsl(r, g, b);
    coverAccent = { h, s };
    s = Math.min(0.92, Math.max(s, 0.52));
    l = Math.min(0.68, Math.max(l, 0.55));

    const root = document.documentElement.style;
    // 主色恒定跟随主题（原版也是主题色而非封面色），
    // 封面只负责渲染氛围光，避免深色封把整套 UI 拉黑。
    root.setProperty('--glow', `hsl(${h} ${Math.round(Math.min(s, 0.6) * 100)}% ${Math.round(l * 0.42 * 100)}%)`);
    root.setProperty('--glow-deep', `hsl(${h} ${Math.round(Math.min(s, 0.6) * 100)}% ${Math.round(l * 0.2 * 100)}%)`);
    // 用户要是把强调色改成"跟随封面"，这里才算出来的主色就派上用场
    applyCoverAccent();
    drawWave();
  };
  img.src = dataUri;
}

function rgbToHsl(r, g, b) {
  r /= 255; g /= 255; b /= 255;
  const max = Math.max(r, g, b), min = Math.min(r, g, b);
  const l = (max + min) / 2;
  if (max === min) return [0, 0, l];
  const d = max - min;
  const s = l > 0.5 ? d / (2 - max - min) : d / (max + min);
  let h;
  if (max === r) h = ((g - b) / d + (g < b ? 6 : 0));
  else if (max === g) h = (b - r) / d + 2;
  else h = (r - g) / d + 4;
  return [Math.round(h * 60), s, l];
}

/* ---------------- 歌词对齐 / 强调色来源 ----------------
   两块都是"用户自己的口味"，只存本地，不进 prefs.json（那是跟机器绑的系统开关）。 */

const LYRIC_ALIGN_KEY = 'dm.lyricAlign';
const ACCENT_FROM_KEY = 'dm.accentFrom';
const ACCENT_CUSTOM_KEY = 'dm.accentCustom';

let lyricAlign = 'left';       // left | center | right
let accentFrom = 'bg';          // bg | theme | cover | custom
let coverAccent = null;        // 当前封面取到的原始 {h, s}
let customAccent = { h: 210, s: 0.68 };   // 用户自己在配色里捏的颜色

try {
  const v = localStorage.getItem(LYRIC_ALIGN_KEY);
  if (v === 'center' || v === 'right') lyricAlign = v;
  const af = localStorage.getItem(ACCENT_FROM_KEY);
  if (af === 'bg' || af === 'theme' || af === 'cover' || af === 'custom') accentFrom = af;
  const ac = (localStorage.getItem(ACCENT_CUSTOM_KEY) || '').split(',');
  if (ac.length === 2) {
    const h = parseInt(ac[0], 10);
    const s = parseFloat(ac[1]);
    if (!isNaN(h) && !isNaN(s)) customAccent = { h: Math.max(0, Math.min(360, h)), s: Math.max(0, Math.min(1, s)) };
  }
} catch {}

/** 首页那几行和全屏歌词页共用一套对齐设定 */
function applyLyricAlign() {
  const home = document.getElementById('hlyricList');
  if (home) home.dataset.align = lyricAlign;
  const ly = document.querySelector('.ly__list');
  if (ly) ly.dataset.align = lyricAlign;
}

function setLyricAlign(v) {
  if (v !== 'left' && v !== 'center' && v !== 'right') return;
  if (v === lyricAlign) return;
  lyricAlign = v;
  try { localStorage.setItem(LYRIC_ALIGN_KEY, v); } catch {}
  applyLyricAlign();
  /* 对齐一改，每行可用宽度就变了，让首页歌词重新量一遍字号 / 折行 */
  try { document.dispatchEvent(new Event('dm:lyric-align')); } catch {}
}

/**
 * 强调色是独立的一轨：只写 --theme-accent 那三个变量。
 *   跟随背景 → 问背景轨拿色：预设用自带按钮色，封面/自定义用它那支色
 *   跟随主题 → 什么都不写，交给 themes.css
 *   封面/自定义 → 自己算
 * 背景用哪个色、明暗是深是浅，一律问 DMVisual，它不再插手背景的事。
 */

/* 只推亮度、绝不动色相：按钮色压在背景上看不清时往上/往下挪，挪到 3:1 就停 */
function srgbLum(r, g, b) {
  const f = (v) => { v /= 255; return v <= 0.03928 ? v / 12.92 : Math.pow((v + 0.055) / 1.055, 2.4); };
  return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
}
function hslToRgb(h, sp, lp) {
  const s = sp / 100, l = lp / 100;
  const k = (n) => (n + h / 30) % 12;
  const a = s * Math.min(l, 1 - l);
  const f = (n) => l - a * Math.max(-1, Math.min(k(n) - 3, Math.min(9 - k(n), 1)));
  return [f(0) * 255, f(8) * 255, f(4) * 255];
}
function guardAccentL(h, sp, l, light) {
  const base = light ? 0.94 : 0.035;
  let cur = l;
  for (let i = 0; i < 30; i++) {
    const [r, g, b] = hslToRgb(h, sp, cur);
    const lum = srgbLum(r, g, b);
    const hi = Math.max(lum, base), lo = Math.min(lum, base);
    if ((hi + 0.05) / (lo + 0.05) >= 3) return cur;
    cur += light ? -2 : 2;
    if (cur <= 14) return 14;
    if (cur >= 94) return 94;
  }
  return cur;
}
function hexToHsl(hex) {
  const s = String(hex).trim().replace('#', '');
  if (!/^[0-9a-f]{3}$|^[0-9a-f]{6}$/i.test(s)) return null;
  const n = s.length === 3 ? s.split('').map((c) => c + c).join('') : s;
  return rgbToHsl(parseInt(n.slice(0, 2), 16), parseInt(n.slice(2, 4), 16), parseInt(n.slice(4, 6), 16));
}

/* 按色相/饱和算一支强调色，亮度按明暗定，再压一遍对比度底线 */
function paintAccent(h, s, minS, light) {
  const sp = Math.round(Math.min(0.92, Math.max(s, minS)) * 100);
  const l = guardAccentL(h, sp, light ? 44 : 62, light);
  const st = document.body.style;
  st.setProperty('--theme-accent', `hsl(${h} ${sp}% ${l}%)`);
  st.setProperty('--theme-accent-strong', `hsl(${h} ${sp}% ${light ? Math.max(16, l - 11) : Math.min(80, l - 13)}%)`);
  st.setProperty('--theme-accent-ink', light ? '#ffffff' : '#08120f');
}

function applyCoverAccent() {
  const light = document.body.classList.contains('light');
  const root = document.documentElement.style;
  const st = document.body.style;

  /* 每次从零算：先把上一支色抹掉，再看这一回该谁说话。
     只抹强调色三个变量，--bg1/--bg2 是背景轨的地盘，一根指头都不碰。 */
  st.removeProperty('--theme-accent');
  st.removeProperty('--theme-accent-strong');
  st.removeProperty('--theme-accent-ink');

  /* 封面色不管有没有选它，都挂到根上：clear 档的「字色 = 跟随封面」要用它，
     背景轨选「跟随专辑封面」时也读它。 */
  if (coverAccent) {
    const csp = Math.round(Math.min(0.9, Math.max(coverAccent.s, 0.52)) * 100);
    root.setProperty('--cover-accent', `hsl(${coverAccent.h} ${csp}% ${light ? 46 : 64}%)`);
  } else {
    root.removeProperty('--cover-accent');
  }
  window.DMCoverAccent = coverAccent ? { h: coverAccent.h, s: coverAccent.s } : null;
  /* 换歌了：背景要是正跟着封面走，它得立刻重画 */
  try {
    if (window.DMVisual && DMVisual.state.src === 'cover' && DMVisual.refreshBg) DMVisual.refreshBg();
  } catch {}

  if (accentFrom === 'theme') return;      /* 交给 themes.css，一个字都不写 */

  if (accentFrom === 'bg') {
    const src = window.DMVisual && DMVisual.bgAccent ? DMVisual.bgAccent() : null;
    if (!src) return;                      /* 背景跟着主题 → 也就是主题那支 */
    if (src.css) {
      /* 预设自带的按钮色是配好的，原样用；只有对比度实在不够才动亮度 */
      st.setProperty('--theme-accent', src.css);
      st.setProperty('--theme-accent-strong', `color-mix(in oklab, ${src.css} 78%, #000)`);
      st.setProperty('--theme-accent-ink', light ? '#ffffff' : '#08120f');
      const c = hexToHsl(src.css);
      if (c) {
        const sp = Math.round(c[1] * 100);
        const fix = guardAccentL(c[0], sp, c[2] * 100, light);
        if (Math.abs(fix - c[2] * 100) >= 1) {
          st.setProperty('--theme-accent', `hsl(${c[0]} ${sp}% ${fix}%)`);
          st.setProperty('--theme-accent-strong',
            `hsl(${c[0]} ${sp}% ${light ? Math.max(16, fix - 11) : Math.min(80, fix - 13)}%)`);
        }
      }
      return;
    }
    paintAccent(src.h, src.s, 0.24, light);
    return;
  }

  if (accentFrom === 'cover') {
    if (!coverAccent) return;
    /* 封面上取的色经常灰得发闷，饱和度抬一档才像"主色" */
    paintAccent(coverAccent.h, coverAccent.s, 0.52, light);
    return;
  }
  if (accentFrom === 'custom') {
    /* 用户自己捏的颜色按他自己的意思来，只兜个底，别把他选的灰染回彩色 */
    paintAccent(customAccent.h, customAccent.s, 0.12, light);
  }
}

/* 强调色和背景各走各的：切来源不会再撤掉对方的设定，这条函数留着只是因为
   调用点多，实际只做"存 + 重算"。 */
function setAccentFrom(v) {
  if (v !== 'bg' && v !== 'theme' && v !== 'cover' && v !== 'custom') return;
  if (v === accentFrom) return;
  accentFrom = v;
  try { localStorage.setItem(ACCENT_FROM_KEY, v); } catch {}
  /* 切回主题这支时，先把上一档写在 body 上的内联强调色撤掉，
     不然内联值会一直压着 themes.css，卡换了色按钮还纹丝不动。 */
  if (v === 'theme') {
    const el = document.body.style;
    el.removeProperty('--theme-accent');
    el.removeProperty('--theme-accent-strong');
    el.removeProperty('--theme-accent-ink');
  }
  /* 刚切过来时封面主色可能还没算过，现算一次 */
  if (v === 'cover' && !coverAccent && lastCover) extractAccent(lastCover);
  applyCoverAccent();
  try { drawWave(); } catch {}
}

/** 用户捏的强调色：h 0~360，s 0~1 */
function setCustomAccent(h, s) {
  customAccent = {
    h: Math.max(0, Math.min(360, Math.round(h))),
    s: Math.max(0, Math.min(1, s))
  };
  try { localStorage.setItem(ACCENT_CUSTOM_KEY, `${customAccent.h},${customAccent.s.toFixed(2)}`); } catch {}
  if (accentFrom !== 'custom') {
    accentFrom = 'custom';
    try { localStorage.setItem(ACCENT_FROM_KEY, 'custom'); } catch {}
  }
  applyCoverAccent();
  /* 让面板上的预览点和滑杆跟着走 */
  const dot = document.getElementById('acDot');
  if (dot) dot.style.background = `hsl(${customAccent.h} ${Math.round(customAccent.s * 100)}% 58%)`;
  const hue = document.getElementById('acHue');
  if (hue && Number(hue.value) !== customAccent.h) hue.value = customAccent.h;
  const sat = document.getElementById('acSat');
  if (sat && Number(sat.value) !== Math.round(customAccent.s * 100)) sat.value = Math.round(customAccent.s * 100);
}

/* ---------------- 渲染 ---------------- */

/**
 * 播放条上的歌名/歌手：先缩字号（缩到下限），缩到底还放不下就转行。
 * 中文歌名常常十几个字，"…" 一截就分不清是哪首了，转两行比截断实用。
 */
function fitBarText() {
  const jobs = [[el.npTitle, 16, 13], [el.npArtist, 13, 11]];
  for (const [node, base, min] of jobs) {
    if (!node) continue;
    node.style.fontSize = '';
    node.classList.remove('is-wrap');
    const box = node.clientWidth;
    if (!box) continue;
    let need = node.scrollWidth;
    if (need <= box) continue;
    let size = Math.max(min, base * (box / need) * 0.985);
    node.style.fontSize = size.toFixed(2) + 'px';
    /* 字体渲染不是严格线性的，量一次不够就再补一次 */
    need = node.scrollWidth;
    if (need > box) size = Math.max(min, size * (box / need) * 0.985);
    node.style.fontSize = size.toFixed(2) + 'px';
    /* 到下限还是超宽：不截断，转两行（字号按下限略放大一点，别一折就比下一行还小） */
    if (node.scrollWidth > box) {
      node.style.fontSize = Math.max(min, base * 0.86).toFixed(2) + 'px';
      node.classList.add('is-wrap');
    }
  }
}

function renderTrack() {
  const t = state.track;
  if (!t) {
    el.heroTitle.textContent = '还没有播放的音乐';
    el.heroSub.textContent = state.items.length ? '从下面的列表里挑一首' : '点左边的按钮选择一个音乐文件夹';
    el.kicker.textContent = state.items.length ? '曲库已就绪' : '从上次停下的地方继续';
    el.npTitle.textContent = '未在播放';
    el.npArtist.textContent = '—';
    /* 上一首可能被缩过字号，换回占位文案要清掉，否则"未在播放"也跟着变小 */
    el.npTitle.style.fontSize = '';
    el.npArtist.style.fontSize = '';
    el.npBadge.textContent = '';
    el.statusChip.textContent = '—';
    el.statusSpec.textContent = '未加载音频';
    el.ctaLabel.textContent = '打开文件夹';
    el.ctaRemain.textContent = '';
    return;
  }

  el.heroTitle.textContent = t.title;
  el.heroSub.textContent = [t.artist, t.album].filter(Boolean).join(' · ');
  el.kicker.textContent = '从上次停下的地方继续';
  el.npTitle.textContent = t.title;
  el.npArtist.textContent = t.artist;
  fitBarText();
  el.npBadge.textContent = t.bits >= 24 ? 'HI-RES 24-BIT' : 'LOSSLESS';
  el.ctaLabel.textContent = state.playing ? '暂停' : '继续';

  const codec = (t.format || '').toUpperCase();
  el.statusChip.textContent = !codec
    ? '—'
    : (t.bits >= 24 ? `Hi-Res ${t.bits}-bit` : `${codec}${t.bits ? ' ' + t.bits + '-bit' : ''}`);
  const specParts = [
    codec,
    t.bits ? `${t.bits} 位` : '',
    t.sampleRate ? `${(t.sampleRate / 1000).toFixed(1)} kHz` : '',
  ].filter(Boolean);
  el.statusSpec.textContent = specParts.length ? specParts.join(' · ') : '未加载音频';
  el.outRate.textContent = t.sampleRate ? '48 kHz' : '—';
}

function renderQueue() {
  el.queue.innerHTML = '';
  const q = state.items;
  el.queueTitle.textContent = q.length ? `接下来 · 共 ${q.length} 首` : '接下来';

  q.forEach((item, i) => {
    const li = document.createElement('li');
    li.className = 'qrow' + (i === state.index ? ' is-current' : '');
    li.dataset.index = String(i);
    li.innerHTML = `
      <span class="qrow__cover cover qrow__cover--empty"></span>
      <span class="qrow__text">
        <span class="qrow__title"></span>
        <span class="qrow__artist"></span>
      </span>
      <span class="qrow__time tnum">${fmt(item.durationMs)}</span>`;
    li.querySelector('.qrow__title').textContent = item.title;
    li.querySelector('.qrow__artist').textContent = [item.artist, item.album].filter(Boolean).join(' · ');
    /* 队列行本来就随 queue 消息带着 96px 缩略图（宿主字段叫 thumb），直接贴上；
       以前只认 item.cover，那个字段宿主从来不发，于是整列队列一直是空框（纸飞机） */
    const rowCover = item.cover || item.thumb || (i === state.index ? lastCover : coverCache.get(ckeyQ(i)));
    const coverNode = li.querySelector('.qrow__cover');
    if (rowCover) {
      coverNode.style.backgroundImage = `url("${rowCover}")`;
      coverNode.classList.remove('qrow__cover--empty');
    } else {
      ensureCoverObserver().observe(li);
    }
    el.queue.appendChild(li);
  });

  // 队列重绘后补一次当前曲封面（applyCoverArt 可能先于本函数跑）
  const cur = el.queue.querySelector('.qrow.is-current .qrow__cover');
  if (cur && lastCover) cur.style.backgroundImage = `url("${lastCover}")`;

  /* 首页两行统计：日期一行，曲目数 + 今日/累计听歌时长另起一行 */
  const todayText = `${new Date().getMonth() + 1}月${new Date().getDate()}日`;
  if (el.metaDate) el.metaDate.textContent = q.length ? todayText : '';
  refreshMetaStats();
}

/* ---------------- 听歌时长 ----------------
   数据在宿主那边（%APPDATA%\DreamMusic\stats.json），页面只负责显示。
   只统计真在出声的时间：暂停、切歌、挂着窗口不说话都不算。 */
function fmtDur(sec) {
  const s = Math.max(0, Math.round(Number(sec) || 0));
  if (s <= 0) return '0 分钟';
  if (s < 60) return '不到 1 分钟';
  const m = Math.round(s / 60);
  if (m < 60) return `${m} 分钟`;
  const h = Math.floor(m / 60);
  const mm = m % 60;
  return mm ? `${h} 小时 ${mm} 分` : `${h} 小时`;
}

function refreshMetaStats() {
  if (!el.metaStats) return;
  const q = state.items.length ? state.items : lib();
  if (!q.length) {
    el.metaStats.innerHTML = '还没有歌曲<span class="dot">·</span>添加一个文件夹就开始';
    return;
  }
  const st = state.stats;
  /* 宿主还没回统计时先用本次会话的时长兜底，免得一直显示"—" */
  const today = st ? fmtDur(st.todaySeconds) : fmtDur(sessionSeconds());
  const total = st ? fmtDur(st.totalSeconds) : '—';
  el.metaStats.innerHTML = `${q.length} 首<span class="dot">·</span>今日 ${today}`
    + `<span class="dot">·</span>累计 ${total}`;
}

function paintStats() {
  if (currentView === 'stats') renderView('stats');
}

function viewStats() {
  const st = state.stats;
  if (!st) {
    return `<header class="vhead"><div><h1>听歌统计</h1><p class="vhead__meta">正在从本机读账本…</p></div></header>`;
  }
  const max = Math.max(60, ...st.days.map((d) => d.seconds));
  return `
    <header class="vhead">
      <div><h1>听歌统计</h1><p class="vhead__meta">只算真在出声的时间，拖着窗口不说话不算</p></div>
    </header>

    <div class="statgrid">
      <div class="statcard"><span class="statcard__num tnum">${fmtDur(st.todaySeconds)}</span><span class="statcard__lab">今天</span></div>
      <div class="statcard"><span class="statcard__num tnum">${fmtDur(st.weekSeconds)}</span><span class="statcard__lab">最近 7 天</span></div>
      <div class="statcard"><span class="statcard__num tnum">${fmtDur(st.totalSeconds)}</span><span class="statcard__lab">累计</span></div>
      <div class="statcard"><span class="statcard__num tnum">${st.trackCount}</span><span class="statcard__lab">听过的曲目</span></div>
    </div>

    <section class="sgroup">
      <h2>最近 7 天</h2>
      <div class="statbars">
        ${st.days.map((d) => `
          <div class="statbar${d.seconds ? '' : ' is-empty'}" title="${d.date} · ${fmtDur(d.seconds)}">
            <span class="statbar__v tnum">${d.seconds >= 60 ? Math.round(d.seconds / 60) : ''}</span>
            <i style="height:${d.seconds ? Math.max(6, Math.round(d.seconds / max * 100)) + '%' : '2px'}"></i>
            <span class="statbar__d">${d.weekday}</span>
          </div>`).join('')}
      </div>
      <p class="snote">${st.days.filter((d) => d.seconds >= 60).length <= 1
        ? '才刚开始记，听几天这里就有曲线了。'
        : '柱子上的数字是分钟；空着的那天就是没听。今天这一根会随着播放往上长。'}</p>
    </section>

    <section class="sgroup">
      <h2>听得最多的艺人</h2>
      ${st.artists.length
        ? `<ol class="statlist">${st.artists.map((x, i) => `
            <li><span class="statlist__i tnum">${i + 1}</span>
            <span class="statlist__t">${safe(x.artist)}</span>
            <span class="statlist__v tnum">${fmtDur(x.seconds)}</span></li>`).join('')}</ol>`
        : '<p class="empty">还没攒够记录，听几首再看。</p>'}
    </section>

    <section class="sgroup">
      <h2>听得最多的歌</h2>
      ${st.tracks.length
        ? `<ol class="statlist">${st.tracks.map((x, i) => `
            <li><span class="statlist__i tnum">${i + 1}</span>
            <span class="statlist__t">${safe(x.title)}<em>${safe(x.artist || '')}</em></span>
            <span class="statlist__v tnum">${fmtDur(x.seconds)}</span></li>`).join('')}</ol>`
        : '<p class="empty">还没攒够记录，听几首再看。</p>'}
    </section>`;
}

/* 半音移调/保音高尚未实现：任何来源的 dm.fx 都落成关闭/0，避免旧存档或旧预设带出假移调。 */
function normalizeFx(raw) {
  try {
    const o = JSON.parse(raw);
    if (!o || typeof o !== 'object') return null;
    return { ...o, keepPitch: false, semitones: 0 };
  } catch {
    return null;
  }
}

/* 导入预设：清掉旧 dm.* 再整包写回，最后刷新页面让所有模块按新设置重来一遍。
   背景图不在预设里，所以 dm.clear.wall 不删也不写，用户原来挑的那张还在。 */
function applyPreset(m) {
  const ls = m.ls || {};
  try {
    const old = [];
    for (let i = 0; i < localStorage.length; i++) {
      const k = localStorage.key(i);
      if (k && k.startsWith('dm.') && k !== 'dm.clear.wall') old.push(k);
    }
    old.forEach((k) => localStorage.removeItem(k));
    Object.keys(ls).forEach((k) => {
      if (k === 'dm.fx') {
        const saved = normalizeFx(ls[k]);
        if (saved) { localStorage.setItem(k, JSON.stringify(saved)); return; }
      }
      localStorage.setItem(k, ls[k]);
    });
  } catch (e) {
    modeToast('预设写入失败：' + e.message);
    return;
  }
  if (m.prefs) { prefs = m.prefs; window.__prefs = prefs; }
  modeToast(`已导入 ${Object.keys(ls).length} 项设置，正在重载界面…`);
  setTimeout(() => { try { location.reload(); } catch {} }, 700);
}

/* 队列排序：只重排 _items，不打断正在放的这一首（顺序落盘，下次还按这个排） */
let queueSort = { key: '', dir: 1 };
try {
  const q = JSON.parse(localStorage.getItem('dm.qsort') || 'null');
  if (q && typeof q.key === 'string') queueSort = { key: q.key, dir: q.dir < 0 ? -1 : 1 };
} catch {}

$('#queueSortBtn')?.addEventListener('click', (e) => {
  e.stopPropagation();
  openSortMenu(e.currentTarget, queueSort, (key, dir) => {
    queueSort = { key, dir };
    try { localStorage.setItem('dm.qsort', JSON.stringify(queueSort)); } catch {}
    send('queue-sort', { field: key || 'none', dir });
    const f = SORT_MENU_FIELDS.find((x) => x.key === key);
    modeToast(key ? `队列按${f.name}${dir > 0 ? '升序' : '降序'}重排` : '队列恢复原始顺序');
  }, { allowDefault: true, title: '播放队列排序' });
});

/* ---------------- 蛇形（波浪）进度条 ----------------
   思路：一块 canvas，自己一帧一帧画。
   · 未播放段：一条水平直线（不是波浪）
   · 已播放段：一条高频正弦小波浪（波长 34px），浪幅从起点 30% 渐升到浪头 100%，
     所以起点是"刚冒头"的微微起伏、越往浪头起伏越饱满，整段像一条活着的蛇
   · 相位（phase）一直往前推，波形就自己往前游，不是原地抖动
   · 浪头：一个圆点 + 一圈淡光晕，当播放头
   暂停时浪幅会平滑收成 0（波浪自己摊平成一条直线），继续播放再缓缓鼓起来。 */
function createSnake(c) {
  if (!c) return null;
  const ctx = c.getContext('2d');
  let W = 0, H = 0, dpr = 1;
  let env = 0;        // 浪幅包络 0..1
  let phase = 0;      // 相位
  let shown = 0;      // 平滑后的播放比例（防止宿主 200ms 一推导致浪头跳格）
  let head = null;    // 拖动时的临时比例，null 表示没在拖（必须是 null，写 0 会让浪头永远卡在最左边）
  let raf = 0, last = 0, tick = 0;
  let colorMain = '#3ddc97', colorBase = 'rgba(255,255,255,.22)';
  let hue = 0;        // 七彩流光的色相游走量（度），一直往前转

  const WAVE_MODE = () => document.body.dataset.seekfx === 'wave';
  const RAINBOW = () => document.body.dataset.seekrainbow === 'on';

  function resize() {
    const r = c.getBoundingClientRect();
    dpr = window.devicePixelRatio || 1;
    W = Math.max(1, Math.round(r.width));
    H = Math.max(1, Math.round(r.height));
    c.width = Math.round(W * dpr);
    c.height = Math.round(H * dpr);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  }

  /* 颜色每 30 帧读一次就够了，别每帧都 getComputedStyle（会强制重算样式，掉帧） */
  function readColors() {
    const cs = getComputedStyle(document.documentElement);
    colorMain = cs.getPropertyValue('--accent').trim() || colorMain;
    colorBase = cs.getPropertyValue('--tone-2').trim() || colorBase;
  }

  function ratioOf() {
    if (head != null) return head;
    return state.durationMs > 0 ? Math.min(1, state.positionMs / state.durationMs) : 0;
  }

  /* 七彩流光：高饱和七色循环。
     一个完整七色周期占 RB_PERIOD 像素，轨道上一共有几个周期就是几道彩虹，
     再整体按 hue 往前推，颜色就像一条彩带在轨道里往前流。
     用一条线性渐变 + 一次 stroke 就能浓淡均匀，比逐段改色省得多。 */
  const RB7 = [
    [255, 32, 74],    // 红
    [255, 126, 0],    // 橙
    [255, 222, 0],    // 黄
    [0, 226, 118],    // 绿
    [0, 168, 255],    // 青蓝
    [124, 77, 255],   // 蓝紫
    [214, 0, 249],    // 紫
  ];
  const RB_PERIOD = 320;   // 一个七色周期占的横向像素
  /* t 是「色标位置」，进位到几就是第几道彩虹，小数部分在相邻两色之间插值 */
  function rbColor(t) {
    const n = RB7.length;
    let x = t % n;
    if (x < 0) x += n;
    const i = Math.floor(x), f = x - i;
    const a = RB7[i], b = RB7[(i + 1) % n];
    const mix = (k) => Math.round(a[k] + (b[k] - a[k]) * f);
    return `rgb(${mix(0)} ${mix(1)} ${mix(2)})`;
  }
  function rainbowGrad(x0, x1, base) {
    const g = ctx.createLinearGradient(x0, 0, x1, 0);
    const span = Math.max(1, x1 - x0);
    const cycles = span / RB_PERIOD;
    const N = Math.max(7, Math.ceil(cycles * 7));
    const shift = (base / 360) * 7;          // 色相推进换算成色标推进
    for (let i = 0; i <= N; i++) {
      const u = i / N;
      g.addColorStop(u, rbColor(shift + u * cycles * 7));
    }
    return g;
  }

  function draw(dt) {
    if (!W || !H) resize();
    if (!W || !H) return;
    if (tick++ % 30 === 0) readColors();

    const target = WAVE_MODE() && (state.playing || head != null) ? 1 : 0;
    env += (target - env) * Math.min(1, dt * 6);
    if (state.playing || env > 0.02) {
      phase += dt * 5.6;                    // 相位推进 = 波形往前游
      hue = (hue + dt * 78) % 360;          // 色相推进 = 彩虹往前流
    }

    /* 浪头位置：拖动时跟手；平时朝目标比例缓动，避免宿主推数据时跳格 */
    const want = ratioOf();
    /* 暂停且没在拖的时候直接对齐：不然刚启动/刚暂停时只画了一帧，
       缓动走不完，进度条会停在离真实位置很远的地方（越靠后越明显） */
    if (!state.playing && head == null) shown = want;
    shown += (want - shown) * (head != null ? 1 : Math.min(1, dt * 14));
    if (Math.abs(want - shown) < 0.0004) shown = want;

    const padL = 4, padR = 4;
    const usable = Math.max(1, W - padL - padR);
    const hx = padL + usable * Math.min(1, Math.max(0, shown));
    const mid = H / 2;
    const amp = 6.2 * env;              // 最大浪幅（CSS px）
    const k = (Math.PI * 2) / 34;       // 波长 34px

    ctx.clearRect(0, 0, W, H);
    ctx.lineCap = 'round';
    ctx.lineJoin = 'round';

    /* 1) 未播放段：直线 */
    ctx.strokeStyle = colorBase;
    ctx.lineWidth = 2.4;
    ctx.beginPath();
    ctx.moveTo(hx, mid);
    ctx.lineTo(W - padR, mid);
    ctx.stroke();

    /* 2) 已播放段：高频小波浪，浪幅从尾端 30% 渐升到浪头 100% */
    const ampAt = (x) => {
      const t = Math.min(1, Math.max(0, (x - padL) / Math.max(1, hx - padL)));
      return mid + amp * (0.3 + 0.7 * t) * Math.sin(k * (x - padL) - phase);
    };
    const rb = RAINBOW();
    /* 浪头那一处的颜色，圆点跟着它走，才不会和线脱节 */
    const rbAt = (x) => rbColor((hue / 360) * 7 + ((x - padL) / RB_PERIOD) * 7);
    ctx.lineWidth = 2.8;
    if (rb) {
      ctx.strokeStyle = rainbowGrad(padL, Math.max(padL + 1, W - padR), hue);
      /* 「精简」档不给外发光，省一次离屏模糊 */
      const glow = document.body.dataset.vfx === 'reduced' ? 0 : 5 + 6 * env;
      ctx.shadowColor = rbAt(hx).replace(')', ' / .5)');
      ctx.shadowBlur = glow;
    } else {
      ctx.strokeStyle = colorMain;
      ctx.shadowBlur = 0;
    }
    ctx.beginPath();
    for (let x = padL; x <= hx; x += 1.5) {
      x === padL ? ctx.moveTo(x, ampAt(x)) : ctx.lineTo(x, ampAt(x));
    }
    ctx.stroke();
    ctx.shadowBlur = 0;

    /* 3) 浪头：实心点 + 淡光晕 */
    const hy = ampAt(hx);
    const headColor = rb ? rbAt(hx) : colorMain;
    ctx.beginPath();
    ctx.arc(hx, hy, 5.6, 0, Math.PI * 2);
    ctx.fillStyle = headColor;
    ctx.fill();
    ctx.globalAlpha = 0.26;
    ctx.beginPath();
    ctx.arc(hx, hy, 9.5, 0, Math.PI * 2);
    ctx.fill();
    ctx.globalAlpha = 1;
  }

  function loop(t) {
    raf = 0;   /* 先把自己标记成"没排下一帧"：万一这一帧里抛异常，kick() 才能重新把它拉起来 */
    /* 主窗口最小化后进了省电档：进度条没人看，别再空转 rAF（回来时 kick() 会重新拉起来） */
    if (document.body.classList.contains('perf-lite')) return;
    const now = t || performance.now();
    const dt = Math.min(0.1, (now - last) / 1000 || 0.016);
    last = now;
    try {
      draw(dt);
    } catch (e) { /* 画崩了也不能把整条进度冻死，下一帧继续 */ }
    /* 只要还在播、在拖、或者浪还没摊平，就继续跑；全都静止或这条轨当前不可见就停掉 rAF 省电 */
    if (WAVE_MODE() && c.offsetParent && (state.playing || head != null || env > 0.02)) {
      raf = requestAnimationFrame(loop);
    }
  }

  function kick() {
    if (!WAVE_MODE() || raf || !c.offsetParent || document.body.classList.contains('perf-lite')) return;
    last = performance.now();
    raf = requestAnimationFrame(loop);
  }

  /* 外部只需要：进度变了 → kick()；模式切换/尺寸变化 → refresh() */
  const api = {
    kick,
    refresh() {
      resize();
      kick();
      draw(0.016);
    },
    setHead(r) {   // 拖动中：传比例；结束传 null
      head = r;
      kick();
      if (r == null) draw(0.016);
    },
    redraw() { draw(0.016); },
  };

  new ResizeObserver(() => { resize(); kick(); }).observe(c);
  window.addEventListener('resize', () => { resize(); kick(); });
  /* 设置页切到波浪 / 切回来时立刻接管或交还 */
  window.addEventListener('dm:exp', () => { resize(); kick(); });
  resize();
  return api;
}
/* 两条轨道共用同一套引擎：底部播放栏一条、现在播放页一条。
   设置里开「波浪」，两条一起游；七彩流光同理，读的是同一个 data-seekrainbow。 */
const snake = createSnake(el.snake);
const npSnake = createSnake(el.npSnake);
const kickSnakes = () => { snake?.kick(); npSnake?.kick(); };

function renderProgress() {
  if (document.body.classList.contains('perf-lite')) return;
  const ratio = state.durationMs > 0 ? Math.min(1, state.positionMs / state.durationMs) : 0;
  el.played.style.width = `${ratio * 100}%`;
  kickSnakes();
  el.timeNow.textContent = fmt(state.positionMs);
  el.timeEnd.textContent = fmt(state.durationMs);
  el.ctaRemain.textContent = state.track && state.durationMs
    ? `剩余 ${fmt(state.durationMs - state.positionMs)}`
    : '';
  drawWave();
}

function setPlaying(on) {
  state.playing = on;
  el.body.classList.toggle('is-playing', on);
  if (state.track) el.ctaLabel.textContent = on ? '暂停' : '继续';
  kickSnakes();   // 播放/暂停切换时让波浪立刻起浪或摊平
  /* 歌词帧循环按需启停：播放时唤醒，暂停时补画最后一帧（摘掉 is-playing）后自然停下 */
  try {
    if (on) { if (window.DMFrameKick) window.DMFrameKick(); }
    else if (window.DMFrameWake) window.DMFrameWake();
  } catch (e) {}
}

/* ---------------- 进度波浪 ---------------- */

let waveW = 0, waveH = 0, waveDpr = 0;
function drawWave() {
  if (document.body.classList.contains('perf-lite')) return;
  if (document.body.dataset.seekfx === 'wave') return;   // 蛇形进度接管时静态波浪隐藏
  const c = el.wave;
  const rect = c.getBoundingClientRect();
  if (!rect.width || !rect.height) return;
  const dpr = window.devicePixelRatio || 1;
  const bw = Math.round(rect.width * dpr), bh = Math.round(rect.height * dpr);
  const ctx = c.getContext('2d');
  /* 只有尺寸/DPI 真变了才重设画布尺寸：每 250ms 重设会不断重建位图 */
  if (bw !== waveW || bh !== waveH || dpr !== waveDpr) {
    c.width = bw;
    c.height = bh;
    waveW = bw;
    waveH = bh;
    waveDpr = dpr;
  }
  ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  ctx.clearRect(0, 0, rect.width, rect.height);

  const h = rect.height, mid = h / 2;
  const css = getComputedStyle(document.documentElement);
  const accent = css.getPropertyValue('--accent').trim() || 'oklch(0.696 0.17 162.48)';
  const idle = css.getPropertyValue('--ink-3').trim() || '#8e8b83';
  const ratio = state.durationMs > 0 ? Math.min(1, state.positionMs / state.durationMs) : 0;
  const playedW = rect.width * ratio;

  ctx.strokeStyle = idle;
  ctx.globalAlpha = 0.35;
  ctx.lineWidth = 1.4;
  ctx.beginPath();
  ctx.moveTo(playedW, mid);
  ctx.lineTo(rect.width, mid);
  ctx.stroke();
  ctx.globalAlpha = 1;

  const amp = state.playing ? 4.2 : 2.2;
  ctx.save();
  ctx.beginPath();
  ctx.rect(0, 0, playedW, h);
  ctx.clip();
  ctx.strokeStyle = accent;
  ctx.lineWidth = 2.2;
  ctx.beginPath();
  for (let x = 0; x <= playedW; x += 2) {
    const y = mid + Math.sin((x / 26) * Math.PI) * amp;
    x === 0 ? ctx.moveTo(x, y) : ctx.lineTo(x, y);
  }
  ctx.stroke();
  ctx.restore();
}

/* ---------------- 宿主消息 ---------------- */

const sessionStart = Date.now();
const sessionSeconds = () => (Date.now() - sessionStart) / 1000;

if (host) {
  host.addEventListener('message', (e) => {
    const m = e.data;
    if (!m || !m.type) return;
    switch (m.type) {
      case 'toast':
        if (m.text) modeToast(m.text);
        break;
      case 'fx':
        fx.rate = normFxRate(m.rate);
        fx.eqEnabled = !!m.eqEnabled;
        fx.eqPreset = m.eqPreset || 'Flat';
        fx.eqGains = normEqGains(m.eqGains, fx.eqPreset);
        fx.abA = typeof m.abA === 'number' ? m.abA : -1;
        fx.abB = typeof m.abB === 'number' ? m.abB : -1;
        fx.sleepTrackEnd = !!m.sleepTrackEnd;
        fx.sleepLeftMs = typeof m.sleepLeftMs === 'number' ? m.sleepLeftMs : -1;
        /* 宿主启动时给的是出厂值，本地存着上次调好的：第一次收到就拿存档盖回去，
           只盖一次，之后用户改什么听宿主的。 */
        if (!fxRestored) {
          fxRestored = true;
          if (fxSaved) {
            fx.rate = normFxRate(fxSaved.rate ?? 1);
            fx.eqEnabled = !!fxSaved.eqEnabled;
            fx.eqPreset = fxSaved.eqPreset || 'Flat';
            fx.eqGains = normEqGains(fxSaved.eqGains, fx.eqPreset);
            saveFx();
            pushSavedFx();
            renderSpeedBadge();
            if (!fxPop.hidden) renderFx();
            break;
          }
        }
        startSleepCountdown(fx.sleepLeftMs);
        /* 以宿主回推的为准再存一次：不管用户是从面板改的还是别处触发的，存档都不会落后 */
        if (fxRestored) saveFx();
        renderSpeedBadge();
        if (!fxPop.hidden) renderFx();
        break;
      case 'sleep':
        fx.sleepLeftMs = -1;
        fx.sleepTrackEnd = false;
        startSleepCountdown(0);
        if (m.text) modeToast(m.text);
        break;
      case 'prefs':
        /* 宿主说了算：托盘/防睡眠存 prefs.json，自启动直接读注册表 */
        prefs = {
          closeToTray: m.closeToTray === undefined ? true : !!m.closeToTray,
          preventSleep: !!m.preventSleep,
          autoStart: !!m.autoStart,
          scanOnStart: m.scanOnStart === undefined ? true : !!m.scanOnStart,
          resumeOnStart: m.resumeOnStart === undefined ? true : !!m.resumeOnStart
        };
        window.__prefs = prefs;
        {
          // 内容没变就别重绘：设置页每重建一次，正在拖的那一行就断一次
          const sig = JSON.stringify(prefs);
          if (sig !== lastPrefsSig && currentView === 'settings') {
            lastPrefsSig = sig;
            const page = $('#pageOther');
            const keep = page ? page.scrollTop : 0;
            renderView('settings');
            if (page) page.scrollTop = keep;
          } else {
            lastPrefsSig = sig;
          }
        }
        break;
      case 'stats':
        state.stats = m;
        paintStats();
        if (currentView === 'stats') renderView('stats');
        refreshMetaStats();
        break;
      case 'ver':
        /* 版本号由宿主从程序集读出来，界面不再手抄一份 */
        appVersion = m.v || '';
        break;
      case 'winstate':
        winState = m;
        {
          const sig = JSON.stringify(m);
          if (sig !== lastWinSig && currentView === 'settings') {
            lastWinSig = sig;
            const page = $('#pageOther');
            const keep = page ? page.scrollTop : 0;
            renderView('settings');
            if (page) page.scrollTop = keep;
          } else {
            lastWinSig = sig;
          }
        }
        break;
      case 'resumed':
        /* 宿主把上次那首摆回来了（暂停、停在原秒数）：说一声，别让人以为自动放歌了 */
        modeToast(`接着上次：${m.title || '上一首'}` + (m.positionMs ? ` · ${fmt(m.positionMs)}` : ''));
        break;
      case 'preset-loaded':
        applyPreset(m);
        break;
      case 'dupes':
        renderDupes(m.groups || []);
        break;
      case 'rescan-done':
        modeToast(m.added ? `扫描完成，新增 ${m.added} 首` : '扫描完成，没有新文件');
        break;
      case 'library':
        state.library = m.items || [];
        /* 宿主把 96px 缩略图一起送来了，先灌进封面缓存：
           列表/首页渲染时能直接贴上，不必为每一行跑一次 get-cover 往返
           （以前那一路往返就是启动后满屏飞机图标的原因）。 */
        state.library.forEach((it, i) => {
          if (it && it.thumb) putCover(ckeyL(i), it.thumb);
        });
        if (currentView && currentView !== 'home') renderView(currentView);
        /* 曲库到位/变化后重算推荐：首页那张卡依赖它 */
        buildRecs(true);
        renderRecs();
        break;
      case 'queue':
        state.items = m.items || [];
        state.index = m.index ?? -1;
        renderQueue();
        renderTrack();
        break;
      case 'cover': {
        // 后端按需回的封面，缓存住，重绘列表时直接用
        if (typeof m.index === 'number') {
          const key = m.size >= 256 ? ckeyBig(m.index) : (m.lib ? ckeyL(m.index) : ckeyQ(m.index));
          if (m.cover) putCover(key, m.cover);
          coverPendingAt.delete(key);
          if (key[0] === 'B') {
            applyRecCover(m.index);
            /* 详情面板的封面是异步要回来的：到了就地贴上去，别整块重绘（滚动位置会跳） */
            if (m.cover && !dPanel.hidden && m.index === dpIndex) {
              const box = dBody.querySelector('.dp__cover');
              if (box) { box.classList.remove('dp__cover--ph'); box.innerHTML = `<img src="${m.cover}" alt="" />`; }
            }
          }
          else applyRowCover(key);
        }
        break;
      }
      case 'perf': {
        /* 宿主在最小化/恢复时推的省电档开关：装饰动画、毛玻璃、频谱由 CSS 和各自模块关掉，
           这里只负责挂类名，并把进度条引擎叫醒一次（恢复时要立刻重画，不能等下一帧数据） */
        const lite = !!m.on;
        document.body.classList.toggle('perf-lite', lite);
        if (lite) {
          document.body.dataset.perfLite = 'on';
          try { if (window.DMFrameStop) window.DMFrameStop(); } catch (e) {}
        } else {
          delete document.body.dataset.perfLite;
          /* 隐藏期间跳过了进度 DOM 更新：摘掉省电档后先按当前状态补画一次 */
          renderProgress();
          try { if (window.DMFrameWake) window.DMFrameWake(); } catch (e) {}
        }
        kickSnakes();
        break;
      }
      case 'track':
        state.index = m.index;
        state.track = { title: m.title, artist: m.artist, album: m.album, path: m.path };
        applyCoverArt(m.cover);
        renderTrack();
        renderProgress();
        notePlayed(state.track);
        syncLyricOffset();
        try { if (window.DMFrameWake) window.DMFrameWake(); } catch (e) {}
        break;
      case 'state':
        state.playing = !!m.playing;
        if (typeof m.rate === 'number') state.rate = m.rate;
        state.durationMs = m.durationMs || 0;
        state.volume = m.volume ?? state.volume;
        state.index = m.index ?? state.index;
        if (m.track) state.track = m.track;
        /* 位置只在「没在拖动、也没有在等跳转回执」时采纳：音量、暂停这些操作都会顺带推一条
           state，不设这道门就会把手指拖到的位置、或刚落下的跳转点，盖回宿主的旧位置。 */
        if (!dragging && !npDragging && state.ackedSid >= state.sid) {
          state.positionMs = m.positionMs || 0;
          window.DMClockApply(state.positionMs);
        }
        setPlaying(state.playing);
        el.volFill.style.width = `${state.volume}%`;
        el.volNum.textContent = `${state.volume}%`;
        renderTrack();
        renderProgress();
        break;
      case 'pos':
        /* 回执门：号不等于最后发出去的那个，说明这条是上一次跳转（或跳转前）的残帧，
           整条丢掉——不能驱动歌词，也不能拿它重锚时钟。宿主没带号时按通行处理，
           免得漏加一个字段就把位置推送全堵死、界面直接冻住。 */
        if (typeof m.sid === 'number' && m.sid !== state.sid) break;
        /* 这个号的第一次出现 = 宿主重建完输出链、位置从落点起算的第一帧，这一帧才放行；
           下面的 DMClockApply 会把时钟重锚到它身上。 */
        if (state.ackedSid < state.sid) state.ackedSid = state.sid;
        /* 正在拖进度条时，别用宿主回推的位置盖掉手指的位置——一盖歌词就"跳回去"，
           看着像跟不上。松手后自然接管。 */
        const prevPos = state.positionMs, prevDur = state.durationMs, prevPlaying = state.playing;
        state.durationMs = m.durationMs;
        if (typeof m.rate === 'number') state.rate = m.rate;
        if (!dragging && !npDragging) {
          state.positionMs = m.positionMs;
          if (m.playing === false) state.playing = false;
          else if (m.playing === true) state.playing = true;
          window.DMClockApply(m.positionMs);
          /* 暂停时宿主仍按节拍推同一个位置：没变就不重绘，别白白踢起波浪 rAF */
          if (prevPos !== state.positionMs || prevDur !== state.durationMs || prevPlaying !== state.playing) renderProgress();
        }
        break;
      case 'error':
        el.npTitle.textContent = '播放失败';
        el.npArtist.textContent = m.message || '';
        break;
    }
  });
}

/* ---------------- 交互 ---------------- */

$('#btnPlay').addEventListener('click', () => {
  if (!state.items.length) return send('open-folder');
  send('toggle');
});
$('#btnPrev').addEventListener('click', () => send('prev'));
$('#btnNext').addEventListener('click', () => send('next'));

$('#btnContinue').addEventListener('click', () => {
  if (!state.items.length) return send('open-folder');
  send('toggle');
});
const btnAlbumEl = $('#btnAlbum');
if (btnAlbumEl) btnAlbumEl.addEventListener('click', () => send('open-files'));

el.queue.addEventListener('click', (e) => {
  const row = e.target.closest('.qrow');
  if (row) send('select', { value: Number(row.dataset.index) });
});

/* 首页那行「191 首曲目 · 今日 … · 累计 … · 听歌统计」：点字进统计页 */
el.metaStats?.addEventListener('click', (e) => {
  if (e.target.closest('[data-act="go-stats"]')) goView('stats');
});

el.heroTiles.addEventListener('click', (e) => {
  const b = e.target.closest('.mini');
  if (!b || b.dataset.lib != null) return;   // 曲库补位的陪衬图不参与选歌
  send('select', { value: Number(b.dataset.index) });
});

let dragging = false;
const seekTo = (clientX) => {
  const r = el.seek.getBoundingClientRect();
  const ratio = Math.min(1, Math.max(0, (clientX - r.left) / r.width));
  /* 拖动中只摆前端预览：进度条跟手、歌词按落点预览，一条 seek 都不发。
     以前这里每 90ms 发一条非 flush seek，解码器位置立刻跳到新落点，声卡还在播旧队列，
     那一截旧声音播完再接上新数据，就是"跳完总差一点、过一会儿又追上来"。 */
  armSeek(ratio * state.durationMs, true);
  snake?.setHead(ratio);   // 拖动时浪头跟手，不等宿主回推
  npSnake?.setHead(ratio);
  renderProgress();
};
el.seek.addEventListener('pointerdown', (e) => {
  if (!state.durationMs) return;
  dragging = true;
  el.seek.classList.add('is-drag');
  el.seek.setPointerCapture(e.pointerId);
  seekTo(e.clientX);
});
el.seek.addEventListener('pointermove', (e) => { if (dragging) seekTo(e.clientX); });
const endSeekDrag = () => {
  if (!dragging) return;
  dragging = false;
  el.seek.classList.remove('is-drag');
  snake?.setHead(null);
  npSnake?.setHead(null);
  /* 松手才真提交一次：重建输出链，然后等宿主回执 */
  window.DMSeekMs(state.positionMs, true);
};
el.seek.addEventListener('pointerup', endSeekDrag);
el.seek.addEventListener('pointercancel', endSeekDrag);
window.addEventListener('pointerup', endSeekDrag);

el.volBar.addEventListener('pointerdown', (e) => {
  const r = el.volBar.getBoundingClientRect();
  setVolume(Math.min(1, Math.max(0, (e.clientX - r.left) / r.width)) * 100);
});
$('#npVolBar').addEventListener('pointerdown', (e) => {
  const r = $('#npVolBar').getBoundingClientRect();
  setVolume(Math.min(1, Math.max(0, (e.clientX - r.left) / r.width)) * 100);
});



$$('[data-action]').forEach((b) =>
  b.addEventListener('click', () => send(b.dataset.action)));

$$('[data-win]').forEach((b) =>
  b.addEventListener('click', () => send('window', { action: b.dataset.win })));

/* 标题栏拖动：交给 C# 做原生拖动，双击最大化 */
const titlebar = $('#titlebar');
titlebar.addEventListener('mousedown', (e) => {
  if (e.target.closest('.winbtn')) return;
  if (e.button !== 0) return;
  send('drag');
  /* C# 原生拖动不产生 pointerup，靠鼠标松开兜底清掉强制可见状态 */
  document.body.classList.add('is-dragging-win');
  const clearDrag = () => {
    document.body.classList.remove('is-dragging-win');
    window.removeEventListener('mouseup', clearDrag);
    window.removeEventListener('blur', clearDrag);
  };
  window.addEventListener('mouseup', clearDrag);
  window.addEventListener('blur', clearDrag);
});
titlebar.addEventListener('dblclick', (e) => {
  if (e.target.closest('.winbtn')) return;
  send('window', { action: 'max' });
});

/* 导航切换：见文件末尾统一导航（含历史/折叠） */

/* 搜索：全库搜索 */
$('#searchInput').addEventListener('input', (e) => {
  const q = e.target.value.trim();
  currentSearch = q;
  if (!q) {
    if (String(currentView).startsWith('search')) paintView('home');
    return;
  }
  goView(`search:${q}`, false);
});
$('#searchInput').addEventListener('keydown', (e) => {
  if (e.key !== 'Enter') return;
  const q = e.currentTarget.value.trim();
  if (q) goView(`search:${q}`);
});

/* 空格播放/暂停 */
window.addEventListener('keydown', (e) => {
  if (e.code === 'Space' && document.activeElement.tagName !== 'INPUT') {
    e.preventDefault();
    if (state.items.length) send('toggle');
  }
});

window.addEventListener('resize', () => { drawWave(); fitGreeting(); });

/* 问候语：时段词 + 可自定义的称呼 + 实时时钟
   称呼存 dm.hello，最多 30 个字；字多了自动缩字号，保证不换行、不溢出 */
const HELLO_KEY = 'dm.hello';
const HELLO_DEFAULT = '亲爱的';
const HELLO_MAX = 30;

function clipHello(v) {
  const s = String(v ?? '').replace(/[\r\n\t]+/g, ' ').trim();
  return Array.from(s).slice(0, HELLO_MAX).join('');
}

function loadHello() {
  try {
    const v = localStorage.getItem(HELLO_KEY);
    if (typeof v === 'string' && v.trim()) return clipHello(v);
  } catch {}
  return HELLO_DEFAULT;
}

let helloName = loadHello();

/* 称呼按「视觉宽度」定字号：中文算 1、英文数字算 0.55
   5 个字以内跟「晚上好」同字号，再长就等比缩，最小 14px，实在长就折行 */
function visualLen(s) {
  return Array.from(String(s || '')).reduce((n, ch) => n + (/[\u0000-\u00ff]/.test(ch) ? 0.55 : 1), 0);
}

function fitGreeting() {
  const g = document.querySelector('.greeting');
  const name = $('#greetingName');
  if (!g || !name) return;
  /* 称呼固定比「晚上好」小一档：0.84 倍，看着像个后缀而不是并列的名字 */
  const base = Math.round((parseFloat(getComputedStyle(g).fontSize) || 42) * 0.84) || 25;
  const w = visualLen(helloName);
  const size = w > 5 ? Math.max(13, Math.round((base * 5) / w)) : Math.max(13, base);
  name.style.fontSize = size + 'px';
}

function applyHelloName() {
  const name = $('#greetingName');
  if (name) name.textContent = helloName;
  fitGreeting();
}

function setHelloName(v) {
  const clipped = clipHello(v);
  helloName = clipped || HELLO_DEFAULT;
  try { localStorage.setItem(HELLO_KEY, helloName); } catch {}
  applyHelloName();
}

/* 时钟只到分钟，十几秒校一次就够，省得每秒重排 */
function tickClock() {
  const holder = $('#greetingClock');
  if (!holder) return;
  const d = new Date();
  const t = `${String(d.getHours()).padStart(2, '0')}:${String(d.getMinutes()).padStart(2, '0')}`;
  if (holder.textContent !== t) holder.textContent = t;
  holder.title = `${d.getMonth() + 1}月${d.getDate()}日 ${t}`;
}

function greetingWordFor(h) {
  return h < 5 ? '凌晨好' : h < 11 ? '早上好' : h < 13 ? '中午好' : h < 18 ? '下午好' : h < 23 ? '晚上好' : '夜深了';
}

/* 首页大字和设置页那两句引用，用的是同一个问候词，跨点一起换 */
function syncGreetingWord() {
  const w = greetingWordFor(new Date().getHours());
  const gw = $('#greetingWord');
  if (gw && gw.textContent !== w) gw.textContent = w;
  const gn = $('#greetWordNote');
  if (gn && gn.textContent !== w) gn.textContent = w;
  const pv = $('#nickPreview');
  if (pv) {
    const t = `${w} ${helloName}`;
    if (pv.textContent !== t) pv.textContent = t;
  }
  return w;
}

(function greeting() {
  syncGreetingWord();
  applyHelloName();
  tickClock();
  setInterval(tickClock, 15000);
  // 跨点后问候词也要跟着变（设置页开着也一起换）
  setInterval(syncGreetingWord, 60000);
})();

/* 启动 */
if (host) {
  send('ready');
  send('stats');
} else {
  // 浏览器演示模式：塞几条假数据，方便单独看页面
  state.items = [
    { title: '夜航西飞', artist: '示例 · 本地曲目', album: '演示专辑', durationMs: 233000 },
    { title: '青玉案', artist: '示例 · 本地曲目', album: '演示专辑', durationMs: 198000 },
    { title: '雾中风景', artist: '示例 · 本地曲目', album: '演示专辑', durationMs: 264000 },
  ];
  state.index = 0;
  state.track = { title: state.items[0].title, artist: state.items[0].artist, album: state.items[0].album };
  state.durationMs = state.items[0].durationMs;
  state.positionMs = 42000;
  renderQueue();
  applyCoverArt(null);
  renderTrack();
  renderProgress();
}

/* 宿主在开窗前已预载曲库和续播曲目，把封面放进初始化脚本：
   页面第一帧直接贴歌手的图，不用先闪一下纸飞机占位再等 track 消息回来 */
{
  const boot = window.__DMBoot;
  if (boot && boot.path && !state.track) {
    state.index = Number.isFinite(boot.index) ? boot.index : -1;
    state.track = {
      title: boot.title || '',
      artist: boot.artist || '',
      album: boot.album || '',
      path: boot.path,
    };
    applyCoverArt(boot.cover || null);
    renderTrack();
  }
}
if (!state.track) { setCover(el.heroCover, null); setCover(el.npCover, null); }
renderProgress();

// 首页永远从顶部开始（渲染后内容变高会把滚动位置顶走）
const homeScroller = document.querySelector('.page');
const resetScroll = () => { if (homeScroller) homeScroller.scrollTop = 0; };
resetScroll();
window.addEventListener('load', resetScroll);









/* ==================================================================
   交互补全：侧栏折叠 / 明暗主题 / 导航历史 / 主播放界面 / 队列抽屉
   ================================================================== */

/* ---------- 侧栏折叠 ---------- */
const railToggle = $('#btnRailToggle');
const setRail = (collapsed) => {
  document.body.classList.toggle('rail-collapsed', collapsed);
  railToggle.classList.toggle('is-on', collapsed);
  railToggle.title = collapsed ? '展开侧栏' : '收起侧栏';
  try { localStorage.setItem('dm.rail', collapsed ? '1' : '0'); } catch {}
};
railToggle.addEventListener('click', () => setRail(!document.body.classList.contains('rail-collapsed')));
try { if (localStorage.getItem('dm.rail') === '1') setRail(true); } catch {}

/* ---------- 界面尺寸：侧栏宽度 / 播放栏左右留白 ----------
   只写两个 CSS 变量（--rail-w / --player-max），不动任何布局结构。
   播放栏另外按自身实测宽度分级（data-fit）：放不下就先收文字、再收次要键、
   最后才收封面，保证任何宽度下都不会把按钮挤在一起。 */
const UI_RAILW_KEY = 'dm.ui.railw';
const UI_WMAX_KEY = 'dm.ui.playermax';
const UI_QW_KEY = 'dm.ui.queuew';
const UI_PH_KEY = 'dm.ui.playerh';
const UI_RAILW_DEF = 56;
const UI_WMAX_DEF = 1400;
const UI_PH_DEF = 88;

function railDefaultW() {
  const v = parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--rail-w'));
  return isFinite(v) ? Math.round(v) : 80;
}
function uiSizeNow() {
  try { localStorage.removeItem('dm.ui.playergap'); } catch {}   /* 旧键作废，别留幽灵值 */
  let rw = parseFloat(localStorage.getItem(UI_RAILW_KEY));
  let wm = parseFloat(localStorage.getItem(UI_WMAX_KEY));
  if (!isFinite(rw) || rw < 56 || rw > 160) rw = UI_RAILW_DEF;
  if (!isFinite(wm)) wm = UI_WMAX_DEF;
  wm = Math.min(1400, Math.max(640, wm));
  let ph = parseFloat(localStorage.getItem(UI_PH_KEY));
  if (!isFinite(ph)) ph = UI_PH_DEF;
  ph = Math.min(140, Math.max(64, ph));
  return { rail: rw, wmax: wm, ph };
}
function applyUiSize() {
  const { rail, wmax, ph } = uiSizeNow();
  const st = document.documentElement.style;
  if (rail > 0) st.setProperty('--rail-w', rail + 'px');
  else st.removeProperty('--rail-w');
  st.setProperty('--player-max', wmax + 'px');
  st.setProperty('--player-body-h', ph + 'px');
  const qw = parseFloat(localStorage.getItem(UI_QW_KEY));
  if (isFinite(qw) && qw >= 240 && qw <= 520) st.setProperty('--queue-w', qw + 'px');
  else st.removeProperty('--queue-w');
  fitPlayerBar();
}
applyUiSize();

/* 播放栏分级：按它自己的宽度选档（1180 窗口下默认落在 0 档，和以前完全一样） */
function fitPlayerBar() {
  const el = document.querySelector('.player');
  if (!el) return;
  const w = el.clientWidth;
  const t = String(w >= 1000 ? 0 : w >= 880 ? 1 : w >= 780 ? 2 : w >= 680 ? 3 : 4);
  if (el.dataset.fit !== t) el.dataset.fit = t;
}
try { new ResizeObserver(fitPlayerBar).observe(document.querySelector('.player')); } catch {}
fitPlayerBar();

/* 侧栏右边缘直接拖动改宽：56–160，松手记住。不需要额外的把手元素，
   栏本身就带 8px 外边距和胶囊圆角，压住最外 8px 就能拉；栏内是图标按钮，
   最外那几像素是空的，不会误触。 */
(function bindRailDrag() {
  const rail = document.querySelector('.rail');
  if (!rail) return;
  let drag = false;
  const paint = (w) => {
    document.documentElement.style.setProperty('--rail-w', w + 'px');
    const s = document.getElementById('uiRailW');
    if (s) s.value = String(w);
    const n = document.getElementById('uiRailWNum');
    if (n) n.textContent = w + 'px';
  };
  const onEdge = (e) => rail.getBoundingClientRect().right - e.clientX <= 8;
  rail.addEventListener('pointermove', (e) => {
    if (drag) {
      paint(Math.round(Math.min(160, Math.max(56, e.clientX - rail.getBoundingClientRect().left))));
      return;
    }
    rail.style.cursor = onEdge(e) ? 'col-resize' : '';
  });
  rail.addEventListener('pointerdown', (e) => {
    if (!onEdge(e)) return;
    e.preventDefault();
    drag = true;
    document.body.classList.add('rail-drag');
    rail.setPointerCapture(e.pointerId);
  });
  const end = () => {
    if (!drag) return;
    drag = false;
    document.body.classList.remove('rail-drag');
    rail.style.cursor = '';
    const v = Math.round(parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--rail-w')) || 0);
    if (v >= 56) { try { localStorage.setItem(UI_RAILW_KEY, String(v)); } catch {} }
  };
  rail.addEventListener('pointerup', end);
  rail.addEventListener('pointercancel', end);
})();

/* 把队列面板搬进主布局，做成一列右侧停靠栏（原来 fixed 在右下角，宽度 400 在 1920 上占掉五分之一） */
(function dockQueue() {
  /* 队列是悬浮在内容层上的整列：挂在 .stage（position:relative）里，
     绝对定位右贴边、上下各留 8px。不参与主布局，展开不会挤压内容。 */
  const q = document.querySelector('.qpanel');
  const stage = document.querySelector('.stage');
  if (!q || !stage || q.parentElement === stage) return;
  stage.appendChild(q);
})();

/* 播放队列面板（右侧那块）拖左边缘改宽：240–520，松手记住。
   之前写死 400px，满屏 1920 上就是屏幕的五分之一，太占地方。 */
(function bindQueueDrag() {
  const q = document.querySelector('.qpanel');
  if (!q) return;
  let drag = false;
  const onEdge = (e) => e.clientX - q.getBoundingClientRect().left <= 8;
  q.addEventListener('pointermove', (e) => {
    if (drag) {
      const r = q.getBoundingClientRect();
      document.documentElement.style.setProperty('--queue-w',
        Math.round(Math.min(520, Math.max(240, r.right - e.clientX))) + 'px');
      return;
    }
    q.style.cursor = onEdge(e) ? 'col-resize' : '';
  });
  q.addEventListener('pointerdown', (e) => {
    if (!onEdge(e)) return;
    e.preventDefault();
    drag = true;
    document.body.classList.add('qpanel-drag');
    q.setPointerCapture(e.pointerId);
  });
  const end = () => {
    if (!drag) return;
    drag = false;
    document.body.classList.remove('qpanel-drag');
    q.style.cursor = '';
    const v = Math.round(parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--queue-w')) || 0);
    if (v >= 240) { try { localStorage.setItem(UI_QW_KEY, String(v)); } catch {} }
  };
  q.addEventListener('pointerup', end);
  q.addEventListener('pointercancel', end);
})();

/* ---------- 明暗主题 ---------- */
const btnTheme = $('#btnTheme');
const setLight = (on) => {
  // 明暗三条来源的优先级在 visuals.js 里排好了：手动覆盖 > 预设自带 > 主题。
  // 这里先把手动这一票投出去，再让主题层切到对应的明暗档（主题卡高亮才不会和实际深浅错位）。
  try { if (window.DMVisual && DMVisual.setLightOverride) DMVisual.setLightOverride(on); } catch {}
  if (window.DMTheme) window.DMTheme.followMode(on);
  else document.body.classList.toggle('light', on);
  try { localStorage.setItem('dm.light', on ? '1' : '0'); } catch {}
  try { if (window.DMVisual && DMVisual.refresh) DMVisual.refresh(); } catch {}
  drawWave(); drawNpWave();
};
btnTheme.addEventListener('click', () => setLight(!document.body.classList.contains('light')));
try { if (localStorage.getItem('dm.light') === '1') document.body.classList.add('light'); } catch {}

/* ---------- 侧边栏按钮：顺序、显隐、主次分界全可自定义 ----------
   侧栏本身不让拖（贴着播放区，手一滑就乱），只在「设置 → 侧边栏按钮」里改。
   dm.railLayout = { order:[id…, '__div__', id…], hidden:[id…] } */
const RAIL_ITEMS = [
  { id: 'home', label: '首页', view: 'home', icon: '<path d="M4 11.2 12 4l8 7.2"/><path d="M6.2 9.6V20h11.6V9.6"/>' },
  { id: 'liked', label: '已喜欢', view: 'liked', icon: '<path d="M12 20s-7-4.4-7-9a4 4 0 0 1 7-2.6A4 4 0 0 1 19 11c0 4.6-7 9-7 9z"/>' },
  { id: 'playlists', label: '播放列表', view: 'playlists', icon: '<path d="M4 7h11M4 12h11M4 17h7"/><path d="M18 9v8"/>' },
  { id: 'radio', label: '电台', view: 'radio', icon: '<circle cx="12" cy="12" r="2.2"/><path d="M8.2 8.2a5.4 5.4 0 0 0 0 7.6M15.8 15.8a5.4 5.4 0 0 0 0-7.6"/><path d="M5.6 5.6a9 9 0 0 0 0 12.8M18.4 18.4a9 9 0 0 0 0-12.8"/>' },
  { id: 'stats', label: '听歌统计', view: 'stats', icon: '<path d="M4 20h16"/><path d="M7.6 20v-5.4M12 20V8.6M16.4 20v-8.6"/>' },
  { id: 'settings', label: '设置', view: 'settings', icon: '<circle cx="12" cy="12" r="3"/><path d="M19.4 15a1.65 1.65 0 0 0 .33 1.82l.06.06a2 2 0 0 1-2.83 2.83l-.06-.06a1.65 1.65 0 0 0-1.82-.33 1.65 1.65 0 0 0-1 1.51V21a2 2 0 0 1-4 0v-.09A1.65 1.65 0 0 0 9 19.4a1.65 1.65 0 0 0-1.82.33l-.06.06a2 2 0 0 1-2.83-2.83l.06-.06a1.65 1.65 0 0 0 .33-1.82 1.65 1.65 0 0 0-1.51-1H3a2 2 0 0 1 0-4h.09A1.65 1.65 0 0 0 4.6 9a1.65 1.65 0 0 0-.33-1.82l-.06-.06a2 2 0 0 1 2.83-2.83l.06.06a1.65 1.65 0 0 0 1.82.33H9a1.65 1.65 0 0 0 1-1.51V3a2 2 0 0 1 4 0v.09a1.65 1.65 0 0 0 1 1.51 1.65 1.65 0 0 0 1.82-.33l.06-.06a2 2 0 0 1 2.83 2.83l-.06.06a1.65 1.65 0 0 0-.33 1.82V9a1.65 1.65 0 0 0 1.51 1H21a2 2 0 0 1 0 4h-.09a1.65 1.65 0 0 0-1.51 1z"/>' },
  { id: 'library', label: '音乐库', view: 'library', icon: '<path d="M9 18V6l9-2v12"/><circle cx="7" cy="18" r="2.2"/><circle cx="16" cy="16" r="2.2"/>' },
  { id: 'openfiles', label: '打开音频文件', act: 'open-files', icon: '<path d="M3.6 7.6a2 2 0 0 1 2-2h3.1l1.8 2h8a2 2 0 0 1 2 2v7.8a2 2 0 0 1-2 2H5.6a2 2 0 0 1-2-2z"/><path d="M12 12.4v4M10 14.4h4"/>' },
  { id: 'artists', label: '歌手', view: 'artists', icon: '<circle cx="12" cy="9" r="3.4"/><path d="M5.5 19.5a6.5 6.5 0 0 1 13 0"/>' },
  { id: 'podcast', label: '播客', view: 'podcast', icon: '<circle cx="12" cy="12" r="8"/><circle cx="12" cy="12" r="3"/><path d="M12 4v2M12 18v2"/>' },
];
const RAIL_MAP = {};
RAIL_ITEMS.forEach((i) => { RAIL_MAP[i.id] = i; });
const RAIL_DIV = '__div__';
const RAIL_DEFAULT = ['home', 'liked', 'playlists', 'radio', 'stats', 'settings', RAIL_DIV,
  'library', 'openfiles', 'artists', 'podcast'];
const RAIL_KEY = 'dm.railLayout';

function loadRailCfg() {
  let raw = null;
  try { raw = JSON.parse(localStorage.getItem(RAIL_KEY) || 'null'); } catch { raw = null; }
  let order = Array.isArray(raw && raw.order) ? raw.order.filter((id) => id === RAIL_DIV || RAIL_MAP[id]) : [];
  order = order.filter((id, i) => order.indexOf(id) === i);
  /* 版本升级后新增的按钮自动补进来，否则用户永远看不见它。
     插在默认顺序里上一个已存在按钮后面，别一股脑甩到最尾（那样会被分组线压成次要样式） */
  RAIL_DEFAULT.forEach((id, i) => {
    if (order.includes(id)) return;
    let at = order.length;
    for (let k = i - 1; k >= 0; k--) {
      const idx = order.indexOf(RAIL_DEFAULT[k]);
      if (idx >= 0) { at = idx + 1; break; }
    }
    order.splice(at, 0, id);
  });
  if (!order.includes(RAIL_DIV)) order.splice(Math.min(5, order.length), 0, RAIL_DIV);
  const hidden = Array.isArray(raw && raw.hidden)
    ? raw.hidden.filter((id) => RAIL_MAP[id] && id !== 'settings') : [];
  return { order, hidden };
}

function saveRailCfg(cfg) {
  try { localStorage.setItem(RAIL_KEY, JSON.stringify(cfg)); } catch {}
}

function renderRail() {
  const cfg = loadRailCfg();
  const nav = $('#railNav');
  const sub = $('#railNavSub');
  const div = $('#railDivider');
  if (!nav || !sub) return;
  nav.innerHTML = '';
  sub.innerHTML = '';
  let bucket = nav;
  cfg.order.forEach((id) => {
    if (id === RAIL_DIV) { bucket = sub; return; }
    if (cfg.hidden.includes(id)) return;
    const it = RAIL_MAP[id];
    if (!it) return;
    const b = document.createElement('button');
    b.className = 'tile' + (bucket === sub ? ' tile--ghost' : '');
    b.title = it.label;
    if (it.view) b.dataset.view = it.view;
    else if (it.act) b.dataset.act = it.act;
    b.innerHTML = '<svg viewBox="0 0 24 24">' + it.icon + '</svg>';
    bucket.appendChild(b);
  });
  if (div) div.hidden = sub.children.length === 0 || nav.children.length === 0;
  paintTiles();
}

/* 设置里的那份列表：整行可拖，眼睛控制显隐，横线本身也能拖 */
const EYE_ON_SVG = '<svg viewBox="0 0 24 24"><path d="M2.6 12S6 5.8 12 5.8 21.4 12 21.4 12 18 18.2 12 18.2 2.6 12 2.6 12z"/><circle cx="12" cy="12" r="3"/></svg>';
const EYE_OFF_SVG = '<svg viewBox="0 0 24 24"><path d="M4 4l16 16"/><path d="M7.4 7.6C4.3 9.5 2.6 12 2.6 12S6 18.2 12 18.2c1.6 0 3-.5 4.2-1.2"/><path d="M10.2 5.9A9.6 9.6 0 0 1 12 5.8c6 0 9.4 6.2 9.4 6.2s-.9 1.7-2.6 3.3"/></svg>';

function railRowsHtml() {
  const cfg = loadRailCfg();
  const eyeOn = EYE_ON_SVG;
  const eyeOff = EYE_OFF_SVG;
  return cfg.order.map((id) => {
    if (id === RAIL_DIV) {
      return `<div class="railedit__row railedit__row--div" data-rid="${RAIL_DIV}" draggable="true">
        <span class="railedit__grip" aria-hidden="true"><i></i><i></i><i></i></span>
        <span class="railedit__name">分组线 —— 线以下的按钮显示为次要样式</span>
      </div>`;
    }
    const it = RAIL_MAP[id];
    const off = cfg.hidden.includes(id);
    const lock = id === 'settings';
    return `<div class="railedit__row${off ? ' is-off' : ''}" data-rid="${id}" draggable="true">
      <span class="railedit__grip" aria-hidden="true"><i></i><i></i><i></i></span>
      <span class="railedit__ico"><svg viewBox="0 0 24 24">${it.icon}</svg></span>
      <span class="railedit__name">${it.label}</span>
      ${lock
        ? '<span class="railedit__tag">常驻</span>'
        : `<button class="railedit__eye" draggable="false" data-act="rail-eye:${id}" title="${off ? '在侧栏显示' : '从侧栏隐藏'}">${off ? eyeOff : eyeOn}</button>`}
    </div>`;
  }).join('');
}

function persistRailFromDom() {
  const box = $('#railEdit');
  if (!box) return;
  const rows = [...box.querySelectorAll('[data-rid]')];
  saveRailCfg({
    order: rows.map((r) => r.dataset.rid),
    hidden: rows.filter((r) => r.classList.contains('is-off')).map((r) => r.dataset.rid),
  });
  renderRail();
}

function bindRailEditor() {
  const box = $('#railEdit');
  if (!box || box.dataset.bound === '1') return;
  box.dataset.bound = '1';
  let dragId = null;
  const clearMarks = () => {
    box.querySelectorAll('[data-rid]').forEach((r) => r.classList.remove('is-over-t', 'is-over-b'));
  };

  box.addEventListener('dragstart', (e) => {
    const row = e.target.closest('[data-rid]');
    // 点在眼睛按钮上不该拖行，否则手一抖就把点击吃掉了（表现为「要连点好几次才生效」）
    if (!row || e.target.closest('.railedit__eye')) { e.preventDefault(); return; }
    dragId = row.dataset.rid;
    row.classList.add('is-drag');
    e.dataTransfer.effectAllowed = 'move';
    try { e.dataTransfer.setData('text/plain', dragId); } catch {}
  });

  box.addEventListener('dragover', (e) => {
    if (!dragId) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = 'move';
    const over = e.target.closest('[data-rid]');
    clearMarks();
    if (!over || over.dataset.rid === dragId) return;
    const r = over.getBoundingClientRect();
    over.classList.add(e.clientY > r.top + r.height / 2 ? 'is-over-b' : 'is-over-t');
  });

  box.addEventListener('drop', (e) => {
    if (!dragId) return;
    e.preventDefault();
    const dragging = box.querySelector(`[data-rid="${dragId}"]`);
    const over = e.target.closest('[data-rid]');
    clearMarks();
    if (!dragging || !over || over === dragging) return;
    const r = over.getBoundingClientRect();
    const after = e.clientY > r.top + r.height / 2;
    over.parentNode.insertBefore(dragging, after ? over.nextSibling : over);
    persistRailFromDom();
  });

  box.addEventListener('dragend', () => {
    dragId = null;
    clearMarks();
    box.querySelectorAll('[data-rid]').forEach((r) => r.classList.remove('is-drag'));
  });
}

/* ---------- 导航与历史 ---------- */
const VIEW_TITLE = {
  home: '首页', radio: '电台', podcast: '播客', settings: '设置',
  library: '音乐库', artists: '歌手', playlists: '播放列表',
  liked: '已喜欢的曲目', recent: '最近播放',
};
let viewStack = ['home'];
let viewPos = 0;

function paintTiles() {
  const base = String(currentView || 'home').split(':')[0];
  $$('.tile[data-view]').forEach((t) => t.classList.toggle('is-active', t.dataset.view === base));
}

function paintView(view) {
  currentView = view;
  paintTiles();
  const home = $('#pageHome');
  const other = $('#pageOther');
  $$('.page').forEach((p) => { p.scrollTop = 0; });
  if (view === 'home') {
    home.hidden = false;
    other.hidden = true;
    home.scrollTop = 0;
    requestAnimationFrame(() => { home.scrollTop = 0; fitGreeting(); });
  } else {
    home.hidden = true;
    other.hidden = false;
    renderView(view);
    other.scrollTop = 0;
    requestAnimationFrame(() => {
      if (currentView === view) other.scrollTop = 0;
    });
  }
  $('#btnBack').classList.toggle('is-on', viewPos > 0);
  $('#btnFwd').classList.toggle('is-on', viewPos < viewStack.length - 1);
  /* 首页/播放页歌词按可见性启停：切回首页时补画一帧并按需重启 */
  try { if (window.DMFrameWake) window.DMFrameWake(); } catch (e) {}
}

/* 外观参数改完要让设置页重画（卡片选中态、滑杆位置、入口显隐都变了）
   重画会丢滚动位置，所以先记下来再放回去，不然每点一次都跳回顶部 */
window.DMRepaintSettings = function () {
  if (currentView !== 'settings') return;
  const page = $('#pageOther');
  const keep = page ? page.scrollTop : 0;
  renderView('settings');
  if (page) page.scrollTop = keep;
};

function goView(view, push = true) {
  if (push) {
    viewStack = viewStack.slice(0, viewPos + 1);
    if (viewStack[viewStack.length - 1] !== view) viewStack.push(view);
    viewPos = viewStack.length - 1;
  }
  paintView(view);
}

document.addEventListener('click', (e) => {
  const tile = e.target.closest('.tile[data-view], .tile[data-act]');
  if (!tile) return;
  if (tile.dataset.act) {
    if (tile.dataset.act === 'open-files') send('open-files');
    return;
  }
  goView(tile.dataset.view);
});

$('#btnBack').addEventListener('click', () => {
  if (viewPos > 0) { viewPos--; paintView(viewStack[viewPos]); }
});
$('#btnFwd').addEventListener('click', () => {
  if (viewPos < viewStack.length - 1) { viewPos++; paintView(viewStack[viewPos]); }
});

/* ---------- 播放模式 ----------
   五种：0 顺序循环 · 1 单曲循环 · 2 随机 · 3 倒序 · 4 播完即停
   规则沿用 DreamMusic 旧版（GitHub guanyanxiao/DreamMusic）：
     · 随机只管「下一首去哪儿」，不动队列本身，也不会连着重复当前这首
     · 倒序 = 列表从后往前放，走到第一首就停；此时「下一首」往编号小的方向
     · 单曲循环 = 一首播完原地重来，手动切歌照常
     · 播完即停 = 播完这首就停下，回到开头等人
   随机按钮是 2 号的开关，循环按钮在 0/1/3/4 之间转。 */
const MODE_NAME = ['顺序循环', '单曲循环', '随机播放', '倒序播放', '播完即停'];
const MODE_TIP = [
  '播完接下一首，到末尾回到第一首',
  '这首播完从头再来',
  '每次从当前列表里随机挑一首，不会连着重复',
  '从后往前放，到第一首就停',
  '这首播完就停，不自动切歌',
];
const MODE_CYCLE = [0, 1, 3, 4]; // 循环按钮经过的顺序态（随机走单独的开关）

const REPEAT_ICON = {
  0: '<path d="M7 7h9l3 3-3 3"/><path d="M17 17H8l-3-3 3-3"/>',
  1: '<path d="M7 7h9l3 3-3 3"/><path d="M17 17H8l-3-3 3-3"/><text x="12" y="15.2" text-anchor="middle" font-size="7" font-weight="700" fill="currentColor" stroke="none">1</text>',
  3: '<path d="M12 4.5v9M8.6 10l3.4 3.4L15.4 10"/><path d="M5.5 18.5h13"/>',
  4: '<path d="M6.5 5v14"/><path d="M10.5 8.2v7.6l6.5-3.8z"/>',
};

let playMode = 0;
try {
  const saved = Number(localStorage.getItem('dm.playmode'));
  if (saved === 0 || saved === 1 || saved === 2 || saved === 3 || saved === 4) playMode = saved;
} catch {}
let lastSeqMode = playMode === 2 ? 0 : playMode; // 随机关掉之后回到哪个顺序态
try {
  const l = Number(localStorage.getItem('dm.playmode.last'));
  if (l === 1 || l === 3 || l === 4) lastSeqMode = l;
} catch {}

const paintModes = () => {
  const random = playMode === 2;
  $$('#btnShuffle, #npShuffle').forEach((b) => {
    b.classList.toggle('is-on', random);
    b.setAttribute('aria-pressed', random ? 'true' : 'false');
    b.title = random ? `随机播放：开 · 再点回到${MODE_NAME[lastSeqMode]}` : '随机播放：关';
  });
  const shown = random ? lastSeqMode : playMode;
  $$('#btnRepeat, #npRepeat').forEach((b) => {
    const svg = b.querySelector('svg');
    if (svg) svg.innerHTML = REPEAT_ICON[shown] || REPEAT_ICON[0];
    b.classList.toggle('is-on', !random && shown !== 0);
    b.dataset.mode = String(shown);
    b.title = random
      ? `循环：${MODE_NAME[lastSeqMode]}（当前随机）· 点一下回到顺序循环`
      : `${MODE_NAME[shown]}：${MODE_TIP[shown]}`;
  });
};

let modeToastTimer = 0;
let resetArmTimer = 0;   // 「恢复默认设置」的二次确认倒计时
function modeToast(text) {
  let node = document.getElementById('modeToast');
  if (!node) {
    node = document.createElement('div');
    node.id = 'modeToast';
    node.className = 'mode-toast';
    document.body.appendChild(node);
  }
  node.textContent = text;
  node.classList.add('is-on');
  clearTimeout(modeToastTimer);
  modeToastTimer = setTimeout(() => node.classList.remove('is-on'), 1400);
}

/* 检测重复文件的结果：一组一块，每份都能直接定位到文件夹 */
function fmtBytes(n) {
  if (!n || n < 1024) return (n || 0) + ' B';
  if (n < 1024 * 1024) return (n / 1024).toFixed(0) + ' KB';
  return (n / 1024 / 1024).toFixed(1) + ' MB';
}

function renderDupes(groups) {
  const box = document.getElementById('dupesBox');
  if (!groups.length) {
    modeToast('没有找到内容相同的文件');
    if (box) { box.hidden = false; box.innerHTML = '<p class="dupes__empty">没有找到内容相同的文件。</p>'; }
    return;
  }
  modeToast(`发现 ${groups.length} 组重复文件`);
  if (!box) return;
  box.hidden = false;
  box.innerHTML = groups.map((g, i) => `
    <div class="dupes__grp">
      <div class="dupes__head">第 ${i + 1} 组 · ${g.length} 份 · 每份 ${fmtBytes(g[0].size)}</div>
      ${g.map((x) => `<div class="dupes__row" title="${safe(x.path)}">
        <span class="dupes__name">${safe(x.title || '(无标题)')}</span>
        <span class="dupes__artist">${safe(x.artist || '')}</span>
        <button class="btn btn--ghost dupes__btn" data-act="reveal-at" data-path="${safe(x.path)}">定位</button>
      </div>`).join('')}
    </div>`).join('');
}

function applyMode(next, opts = {}) {
  if (next === 2) {
    if (playMode !== 2) lastSeqMode = playMode;
  } else {
    lastSeqMode = next;
  }
  playMode = next;
  try {
    localStorage.setItem('dm.playmode', String(playMode));
    localStorage.setItem('dm.playmode.last', String(lastSeqMode));
  } catch {}
  paintModes();
  if (!opts.silent) send('play-mode', { mode: playMode });
  if (!opts.quiet) modeToast(playMode === 2 ? '随机播放' : MODE_NAME[playMode]);
  if (currentView === 'settings') {
    if (window.DMRepaintSettings) window.DMRepaintSettings();
    else paintView('settings');
  }
}

const toggleShuffle = () => applyMode(playMode === 2 ? lastSeqMode : 2);
const cycleRepeat = () => {
  if (playMode === 2) return applyMode(0);
  const at = MODE_CYCLE.indexOf(playMode);
  applyMode(MODE_CYCLE[(at + 1) % MODE_CYCLE.length]);
};
$$('#btnShuffle, #npShuffle').forEach((b) => b.addEventListener('click', toggleShuffle));
$$('#btnRepeat, #npRepeat').forEach((b) => b.addEventListener('click', cycleRepeat));
paintModes();
send('play-mode', { mode: playMode }); // 把上次的模式交回宿主，切歌行为从第一首起就对

/* ---------- 喜欢 ---------- */
const likeKey = (t) => (t ? `${t.title}||${t.artist || ''}` : '');
const liked = new Set();
try { JSON.parse(localStorage.getItem('dm.liked') || '[]').forEach((k) => liked.add(k)); } catch {}

const paintLike = () => {
  const on = liked.has(likeKey(state.track));
  $$('#btnLike, #npLike').forEach((b) => b.classList.toggle('is-on', on));
};
const toggleLike = () => {
  const k = likeKey(state.track);
  if (!k) return;
  liked.has(k) ? liked.delete(k) : liked.add(k);
  try { localStorage.setItem('dm.liked', JSON.stringify([...liked])); } catch {}
  paintLike();
};
$$('#btnLike, #npLike').forEach((b) => b.addEventListener('click', toggleLike));

/* ---------- 静音 ---------- */
let lastVolume = 80;
const paintVolume = () => {
  $$('#volFill, #npVolFill').forEach((n) => (n.style.width = `${state.volume}%`));
  $$('#volNum, #npVolNum').forEach((n) => (n.textContent = `${state.volume}%`));
  const muted = state.volume === 0;
  $$('#btnMute, #npMute').forEach((b) => b.classList.toggle('is-on', muted));
};
const setVolume = (v) => {
  state.volume = Math.max(0, Math.min(100, Math.round(v)));
  if (state.volume > 0) lastVolume = state.volume;
  paintVolume();
  send('volume', { value: state.volume });
};
$$('#btnMute, #npMute').forEach((b) =>
  b.addEventListener('click', () => setVolume(state.volume === 0 ? lastVolume || 80 : 0)));

/* 滚轮调音量：鼠标停在哪块音量控件上（含数字、图标），滚一格 ±5%，按住 Shift 变 ±1% 微调 */
let volWheelTimer = 0;
$$('.volume').forEach((v) => {
  v.title = '滚轮调音量（按住 Shift 微调）';
  v.addEventListener('wheel', (e) => {
    e.preventDefault();
    const dir = e.deltaY < 0 ? 1 : -1;
    const step = e.shiftKey ? 1 : 5;
    setVolume(state.volume + dir * step);
    /* 滚的时候给个短促的高亮，不然滚半天看不出到底动没动 */
    v.classList.add('is-live');
    clearTimeout(volWheelTimer);
    volWheelTimer = setTimeout(() => v.classList.remove('is-live'), 450);
  }, { passive: false });
});

/* ---------- 主播放界面 ---------- */
const npView = $('#nowPlaying');
const npArt = $('#npArt');

function drawNpWave() { /* 预留：频谱画布 */ }

function syncNowPlaying() {
  const t = state.track;
  $('#npBigTitle').textContent = t ? t.title : '还没有播放的音乐';
  $('#npBigArtist').textContent = t ? (t.artist || '未知艺人') : '选一首开始';
  $('#npAlbum').textContent = t ? [t.album, t.artist].filter(Boolean).join(' · ') : '正在播放';
  $('#npBigSpec').textContent = (el.statusSpec.textContent || '').replace('未加载音频', '');
  npArt.classList.toggle('has-cover', !!lastCover);
  if (lastCover) {
    npArt.style.backgroundImage = `url("${lastCover}")`;
  } else {
    npArt.style.backgroundImage = '';
  }
  const ratio = state.durationMs > 0 ? Math.min(1, state.positionMs / state.durationMs) : 0;
  $('#npSeekFill').style.width = `${ratio * 100}%`;
  $('#npSeekKnob').style.left = `${ratio * 100}%`;
  $('#npTimeNow').textContent = fmt(state.positionMs);
  $('#npTimeEnd').textContent = fmt(state.durationMs);
  paintLike();
  paintVolume();
  paintModes();
}

function openNp() {
  if (!state.track) return;
  npView.hidden = false;
  syncNowPlaying();
  /* 打开播放页时歌词/频谱此前可能处于停止态，立即补画并按需重启 */
  try { if (window.DMFrameWake) window.DMFrameWake(); } catch (e) {}
  /* 这一页刚显示出来，canvas 之前量到的是 0×0，进场后重算一次尺寸再起浪 */
  requestAnimationFrame(() => { npSnake?.refresh(); });
}
function closeNp() {
  npView.hidden = true;
  try { if (window.DMFrameWake) window.DMFrameWake(); } catch (e) {}
}

/* 点播放栏左侧那块（封面 + 歌名）：行为交给设置里的「点击封面时」三选一 */
$('#btnNowPlaying').addEventListener('click', (e) => {
  const mode = (window.DMExp && DMExp.coverAction) ? DMExp.coverAction() : 'immersive';
  if (mode === 'none') return;
  if (mode === 'info') {
    /* 别让这次点击继续冒泡到 document 的"点外面就关"，否则刚开就被关掉 */
    e.stopPropagation();
    setInfoPop(el.infoPop ? el.infoPop.hidden : true);
    return;
  }
  openNp();
});

/* 音频信息弹层 —— 原来横贯底部的状态栏整条收进 ⓘ 按钮 */
function setInfoPop(open) {
  if (!el.infoPop) return;
  el.infoPop.hidden = !open;
  el.btnAudioInfo?.setAttribute('aria-expanded', open ? 'true' : 'false');
  // 两个弹层都贴在播放条上，同时开会互相盖住
  if (open) setFxOpen(false);
}
el.btnAudioInfo?.addEventListener('click', (e) => {
  e.stopPropagation();
  setInfoPop(el.infoPop.hidden);
});
el.infoPopClose?.addEventListener('click', () => setInfoPop(false));
/* 弹层里的「查看曲目详情」：弹层挂在播放条上，不在 #viewRoot 子树里，
   走不到那边的 data-act 委托，这里单独绑。
   state.index 是队列下标，详情面板吃的是曲库下标，得先换算。 */
function detailIndexOfCurrent() {
  const cur = state.items[state.index];
  if (!cur) return -1;
  const L = lib();
  let i = L.indexOf(cur);
  if (i >= 0) return i;
  if (cur.path) { i = L.findIndex((x) => x.path === cur.path); if (i >= 0) return i; }
  /* 队列项是后端推的轻量副本，不带 path，也不和曲库共享对象引用，
     只能按 曲名 + 艺人 + 专辑 回查；再拿不准则退化到 曲名 + 艺人 */
  const same = (a, b) => (a || '') === (b || '');
  i = L.findIndex((x) => x.title === cur.title && same(x.artist, cur.artist) && same(x.album, cur.album)
    && (!cur.durationMs || !x.durationMs || Math.abs(x.durationMs - cur.durationMs) < 1500));
  if (i >= 0) return i;
  return L.findIndex((x) => x.title === cur.title && same(x.artist, cur.artist));
}
el.infoPop?.addEventListener('click', (e) => {
  if (!e.target.closest('[data-act="dp-current"]')) return;
  e.stopPropagation();
  setInfoPop(false);
  const i = detailIndexOfCurrent();
  if (i >= 0) openDetail(i);
});
document.addEventListener('click', (e) => {
  if (!el.infoPop || el.infoPop.hidden) return;
  if (el.infoPop.contains(e.target) || el.btnAudioInfo.contains(e.target)) return;
  setInfoPop(false);
});
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape' && el.infoPop && !el.infoPop.hidden) { setInfoPop(false); }
});

/* ---------- 播放增强面板：速度 / 均衡 / A-B / 睡眠 ----------
   挂在播放条上方，鼠标移开就收（用户要的"离开自动关闭"），
   点面板外面、按 Esc 同样关闭；拖滑块或拉下拉时先不抢关。 */
const fx = {
  rate: 1,
  eqEnabled: false,
  eqPreset: 'Flat',
  eqGains: [0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
  abA: -1,
  abB: -1,
  sleepLeftMs: -1,
  sleepTrackEnd: false,
};
const fxPop = $('#fxPop');
const btnFx = $('#btnFx');
let fxLeaveTimer = 0;
let fxSleepDeadline = 0;
let fxSleepTick = 0;

/* 系统开关：页面只存影子，真实状态一律以宿主回推为准 */
let prefs = { closeToTray: true, preventSleep: true, autoStart: false, scanOnStart: true, resumeOnStart: true };

/* Windows 集成现状：宿主推上来的（关联了几种格式、系统媒体控制通不通） */
let winState = null;
/* 版本号占位，ready 时由宿主推上来 */
let appVersion = '';
// 宿主推过来的设置/集成状态，内容没变就不重绘设置页（重绘会打断侧栏拖拽）
let lastPrefsSig = '';
let lastWinSig = '';
window.__prefs = prefs;

/* 速度/均衡是长期偏好，下次开应用还要在；A-B 和睡眠是一次性动作，不存。 */
const FX_KEY = 'dm.fx';
const fxSaved = (() => {
  try {
    const raw = localStorage.getItem(FX_KEY);
    if (!raw) return null;
    const saved = normalizeFx(raw);
    if (!saved) return null;
    try { localStorage.setItem(FX_KEY, JSON.stringify(saved)); } catch {}
    return saved;
  } catch {
    return null;
  }
})();
let fxRestored = false;
/* 宿主 ready 回推的 fx 可能早于桥接事件监听就绪而丢掉：在收到首条 fx 前主动补问几次，
   这样重启后 localStorage 里的 EQ 开关/增益能立刻恢复，而不是等下一次切歌才生效。 */
(function syncHostFx(tries) {
  if (fxRestored || tries <= 0) return;
  send('fx-state');
  setTimeout(() => syncHostFx(tries - 1), 300);
})(12);

function saveFx() {
  try {
    localStorage.setItem(FX_KEY, JSON.stringify({
      rate: fx.rate,
      // 半音/保调尚未实现：落盘固定关闭与 0
      keepPitch: false,
      semitones: 0,
      eqEnabled: fx.eqEnabled,
      eqPreset: fx.eqPreset,
      eqGains: fx.eqGains.map((v) => Math.round(v * 100) / 100),
    }));
  } catch { /* 隐私模式写不进去就算了，不影响播放 */ }
}

function pushSavedFx() {
  if (!fxSaved) return;
  const preset = fxSaved.eqPreset || 'Flat';
  // 先落 EQ 再发 speed：宿主 speed 回推的 fx 会带上此刻的 EQ 状态，反过来会把刚恢复的 EQ 盖回 Flat。
  send('eq', {
    enabled: fxSaved.eqEnabled ? 1 : 0,
    preset,
    gains: normEqGains(fxSaved.eqGains, preset),
  });
  send('speed', { value: normFxRate(fxSaved.rate ?? 1) });
}

const EQ_PRESETS = [
  ['Flat', '平直', [0, 0, 0, 0, 0, 0, 0, 0, 0, 0]],
  ['Bass', '低音增强', [4, 3, 2, 1, 0, 0, 0, 0, 0, 0]],
  ['Vocal', '人声清晰', [-2, -1, 0, 2, 3, 4, 3, 1, 0, -1]],
  ['Pop', '流行', [-1, 1, 2, 2, 0, -1, 1, 2, 2, 1]],
  ['Rock', '摇滚', [3, 2, 0, -1, -1, 1, 2, 3, 3, 2]],
  ['Classical', '古典', [3, 2, 1, 0, -1, -1, 0, 2, 3, 4]],
  ['Jazz', '爵士', [2, 1, 0, 2, -1, -1, 0, 1, 2, 3]],
  ['Custom', '自定义', null],
];
const EQ_FREQ_LABELS = ['31', '62', '125', '250', '500', '1k', '2k', '4k', '8k', '16k'];

function eqPresetGains(id) {
  const p = EQ_PRESETS.find((x) => x[0] === id);
  return p && p[2] ? p[2].slice() : null;
}

function normEqGains(arr, preset) {
  const base = Array.isArray(arr) && arr.length ? arr : (eqPresetGains(preset) || []);
  return Array.from({ length: 10 }, (_, i) => {
    const v = Number(base[i]);
    return Number.isFinite(v) ? Math.max(-12, Math.min(12, v)) : 0;
  });
}

function fmtEqDb(v) {
  const n = Math.round(v * 10) / 10;
  if (Math.abs(n) < 0.05) return '0';
  return n > 0 ? `+${fxTrim(n)}` : fxTrim(n);
}

const fxTrim = (v) => String(Math.round(v * 100) / 100);
const normFxRate = (v) => {
  const n = Number(v);
  return Number.isFinite(n) ? Math.max(0.5, Math.min(2, n)) : 1;
};
const fxTimeText = (ms) => {
  if (!(ms > 0)) return '0:00';
  const s = Math.round(ms / 1000);
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
};

$('#fxEqPreset').innerHTML = EQ_PRESETS.map(([id, name]) => `<option value="${id}">${name}</option>`).join('');
$('#fxEqBands').innerHTML = EQ_FREQ_LABELS.map((label, i) => `
  <label class="fx-eq__band" title="${label} Hz">
    <span class="fx-eq__val tnum" data-eq-val="${i}">0</span>
    <span class="fx-eq__slot">
      <input class="fx-eq__range" data-eq-band="${i}" type="range" min="-12" max="12" step="1"
        value="0" aria-label="${label} Hz 增益">
    </span>
    <span class="fx-eq__hz tnum">${label}</span>
  </label>`).join('');

function paintEqBands() {
  const bands = $('#fxEqBands');
  if (!bands) return;
  bands.querySelectorAll('[data-eq-band]').forEach((el) => {
    const i = Number(el.dataset.eqBand);
    const g = Number.isFinite(fx.eqGains[i]) ? fx.eqGains[i] : 0;
    el.value = String(g);
    el.style.setProperty('--fill', `${((g + 12) / 24) * 100}%`);
    const val = bands.querySelector(`[data-eq-val="${i}"]`);
    if (val) val.textContent = fmtEqDb(g);
  });
}

const eqPayload = () => ({
  enabled: fx.eqEnabled ? 1 : 0,
  preset: fx.eqPreset,
  gains: fx.eqGains.map((v) => Math.round(v * 100) / 100),
});
let eqPushRaf = 0;
function sendEqNow() {
  if (eqPushRaf) { cancelAnimationFrame(eqPushRaf); eqPushRaf = 0; }
  send('eq', eqPayload());
}
function sendEqLive() {
  if (eqPushRaf) return;
  eqPushRaf = requestAnimationFrame(() => {
    eqPushRaf = 0;
    send('eq', eqPayload());
  });
}

function paintFxRate() {
  $('#fxRateLabel').textContent = `${fxTrim(fx.rate)}×`;
  $('#fxRate').value = String(fx.rate);
  document.querySelectorAll('#fxRateChips [data-rate]').forEach((b) => {
    b.classList.toggle('is-on', Math.abs(Number(b.dataset.rate) - fx.rate) < 0.001);
  });
  renderSpeedBadge();
}

/* 播放条上的倍速徽标：非默认状态才出现，省得用户以为音频或软件出毛病 */
function renderSpeedBadge() {
  const badge = $('#speedBadge');
  if (!badge) return;

  const rateOff = Math.abs(fx.rate - 1) > 0.005;

  badge.hidden = !rateOff;
  btnFx?.classList.toggle('is-active', rateOff);
  if (!rateOff) {
    badge.textContent = '';
    badge.title = '';
    return;
  }

  badge.innerHTML = `<span class="sb-rate">${fxTrim(fx.rate)}×</span>`;
  badge.title = `${fxTrim(fx.rate)} 倍速播放（音高跟着变） · 点这里调整`;
}

function renderSleepLabel() {
  const left = fxSleepDeadline ? fxSleepDeadline - Date.now() : -1;
  const label = $('#fxSleepLabel');
  if (left > 0) label.textContent = `剩 ${fxTimeText(left)}`;
  else if (fx.sleepTrackEnd) label.textContent = '本曲结束';
  else label.textContent = '';
  $('#fxSleepCancel').hidden = !(left > 0 || fx.sleepTrackEnd);
  $('#fxSleepTrack').classList.toggle('is-on', fx.sleepTrackEnd);
  renderSleepBadge(left);
}

/* 播放条上的睡眠定时徽标：和倍速徽标同一行，有定时才出现 */
const SLEEP_ICON =
  '<svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="13.2" r="7.2"/>' +
  '<path d="M12 9.3v4l2.6 1.6"/><path d="M9.4 2.7h5.2"/></svg>';

function renderSleepBadge(leftArg) {
  const badge = $('#sleepBadge');
  if (!badge) return;
  const left = typeof leftArg === 'number' ? leftArg : fxSleepDeadline ? fxSleepDeadline - Date.now() : -1;
  if (!badge.dataset.ready) {
    badge.dataset.ready = '1';
    badge.innerHTML = `${SLEEP_ICON}<span class="sleep-badge__t"></span>`;
  }
  const txt = badge.querySelector('.sleep-badge__t');

  if (left > 0) {
    badge.hidden = false;
    txt.textContent = fxTimeText(left);
    badge.classList.toggle('is-urgent', left <= 60000);
    badge.title = `睡眠定时还有 ${fxTimeText(left)} · 点这里调整或取消`;
    return;
  }
  if (fx.sleepTrackEnd) {
    badge.hidden = false;
    txt.textContent = '本曲结束';
    badge.classList.remove('is-urgent');
    badge.title = '本曲播完就暂停 · 点这里调整或取消';
    return;
  }
  badge.hidden = true;
  badge.classList.remove('is-urgent');
  if (txt) txt.textContent = '';
  badge.title = '';
}

function renderFx() {
  paintFxRate();

  $('#fxKeepPitch').classList.remove('is-on');
  $('#fxKeepPitch').setAttribute('aria-checked', 'false');

  $('#fxEqOn').classList.toggle('is-on', fx.eqEnabled);
  $('#fxEqOn').setAttribute('aria-checked', fx.eqEnabled ? 'true' : 'false');
  if ($('#fxEqPreset').value !== fx.eqPreset) $('#fxEqPreset').value = fx.eqPreset;
  paintEqBands();

  const abState = $('#fxAbState');
  if (fx.abA >= 0 && fx.abB > fx.abA) abState.textContent = `${fxTimeText(fx.abA)} – ${fxTimeText(fx.abB)}`;
  else if (fx.abA >= 0) abState.textContent = `A ${fxTimeText(fx.abA)}`;
  else abState.textContent = '未设置';
  $('#fxAbToggle').classList.toggle('is-on', fx.abA >= 0 && fx.abB > fx.abA);

  renderSleepLabel();
}

function setFxOpen(open) {
  fxPop.hidden = !open;
  btnFx?.setAttribute('aria-expanded', open ? 'true' : 'false');
  clearTimeout(fxLeaveTimer);
  if (!open) return;
  setInfoPop(false);
  renderFx();
}

btnFx?.addEventListener('click', (e) => {
  e.stopPropagation();
  setFxOpen(fxPop.hidden);
});

$('#speedBadge')?.addEventListener('click', (e) => {
  e.stopPropagation();
  setFxOpen(true);
});
$('#sleepBadge')?.addEventListener('click', (e) => {
  e.stopPropagation();
  setFxOpen(true);
});

/* 离开即关：留一点缓冲，免得从按钮挪到面板的路上被误判 */
fxPop.addEventListener('mouseleave', () => {
  clearTimeout(fxLeaveTimer);
  fxLeaveTimer = setTimeout(() => {
    const active = document.activeElement;
    if (active && fxPop.contains(active) && active.tagName === 'SELECT') return;
    setFxOpen(false);
  }, 420);
});
fxPop.addEventListener('mouseenter', () => clearTimeout(fxLeaveTimer));

document.addEventListener('click', (e) => {
  if (fxPop.hidden) return;
  if (fxPop.contains(e.target) || btnFx?.contains(e.target)) return;
  setFxOpen(false);
});
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape' && !fxPop.hidden) setFxOpen(false);
});

/* 速度：拖动只改显示，松手或点预设才下发；宿主热切变速不重开文件 */
$('#fxRate').addEventListener('input', (e) => {
  fx.rate = normFxRate(e.target.value);
  paintFxRate();
});
$('#fxRate').addEventListener('change', (e) => {
  fx.rate = normFxRate(e.target.value);
  paintFxRate();
  send('speed', { value: fx.rate });
  saveFx();
});
$('#fxRateChips').addEventListener('click', (e) => {
  const btn = e.target.closest('[data-rate]');
  if (!btn) return;
  fx.rate = normFxRate(btn.dataset.rate);
  paintFxRate();
  send('speed', { value: fx.rate });
  saveFx();
});

$('#fxEqOn').addEventListener('click', () => {
  fx.eqEnabled = !fx.eqEnabled;
  renderFx();
  sendEqNow();
  saveFx();
});
$('#fxEqPreset').addEventListener('change', (e) => {
  fx.eqPreset = e.target.value;
  if (fx.eqPreset !== 'Custom') {
    const gains = eqPresetGains(fx.eqPreset);
    if (gains) fx.eqGains = gains;
  }
  renderFx();
  sendEqNow();
  saveFx();
});
$('#fxEqBands').addEventListener('input', (e) => {
  const el = e.target.closest('[data-eq-band]');
  if (!el) return;
  const i = Number(el.dataset.eqBand);
  fx.eqGains[i] = Math.max(-12, Math.min(12, Number(el.value) || 0));
  fx.eqPreset = 'Custom';
  if ($('#fxEqPreset').value !== 'Custom') $('#fxEqPreset').value = 'Custom';
  el.style.setProperty('--fill', `${((fx.eqGains[i] + 12) / 24) * 100}%`);
  const val = $('#fxEqBands').querySelector(`[data-eq-val="${i}"]`);
  if (val) val.textContent = fmtEqDb(fx.eqGains[i]);
  sendEqLive();
});
$('#fxEqBands').addEventListener('change', (e) => {
  const el = e.target.closest('[data-eq-band]');
  if (!el) return;
  const i = Number(el.dataset.eqBand);
  fx.eqGains[i] = Math.max(-12, Math.min(12, Number(el.value) || 0));
  fx.eqPreset = 'Custom';
  if ($('#fxEqPreset').value !== 'Custom') $('#fxEqPreset').value = 'Custom';
  sendEqNow();
  saveFx();
});

$('#fxAbToggle').addEventListener('click', () => {
  const row = $('#fxAbRow');
  row.hidden = !row.hidden;
  $('#fxAbToggle').setAttribute('aria-expanded', row.hidden ? 'false' : 'true');
});
$('#fxAbA').addEventListener('click', () => send('ab-loop', { action: 'a' }));
$('#fxAbB').addEventListener('click', () => send('ab-loop', { action: 'b' }));
$('#fxAbClear').addEventListener('click', () => send('ab-loop', { action: 'clear' }));

$('#fxSleepChips').addEventListener('click', (e) => {
  const btn = e.target.closest('[data-min]');
  if (!btn) return;
  send('sleep', { minutes: Number(btn.dataset.min) });
});
$('#fxSleepTrack').addEventListener('click', () => send('sleep', { mode: 'track-end' }));
$('#fxSleepCancel').addEventListener('click', () => send('sleep', { mode: 'cancel' }));

/* 自定义分钟数：1~720 分钟，回车也能开始 */
function startCustomSleep() {
  const input = $('#fxSleepCustom');
  let n = Math.round(Number(input.value));
  if (!Number.isFinite(n) || n <= 0) {
    input.focus();
    input.select();
    return;
  }
  n = Math.min(720, Math.max(1, n));
  input.value = String(n);
  send('sleep', { minutes: n });
  startSleepCountdown(n * 60000);
}
$('#fxSleepCustomGo').addEventListener('click', startCustomSleep);
$('#fxSleepCustom').addEventListener('keydown', (e) => {
  if (e.key === 'Enter') {
    e.preventDefault();
    startCustomSleep();
  }
});

/* 倒计时在前端走秒，后端只在到点时喊一声 */
function startSleepCountdown(leftMs) {
  clearInterval(fxSleepTick);
  fxSleepDeadline = leftMs > 0 ? Date.now() + leftMs : 0;
  renderSleepLabel();
  if (!fxSleepDeadline) return;
  fxSleepTick = setInterval(() => {
    if (!fxSleepDeadline) { clearInterval(fxSleepTick); return; }
    if (Date.now() > fxSleepDeadline) {
      fxSleepDeadline = 0;
      clearInterval(fxSleepTick);
    }
    renderSleepLabel();
  }, 1000);
}

$('#btnExpand').addEventListener('click', openNp);
/* 迷你播放条：独立小窗（win32 原生），跟主窗口的最小化互不影响 */
const btnMiniBarEl = document.getElementById('btnMiniBar');
btnMiniBarEl?.addEventListener('click', () => {
  const on = btnMiniBarEl.getAttribute('aria-pressed') !== 'true';
  btnMiniBarEl.setAttribute('aria-pressed', String(on));
  send('mini-bar', { action: on ? 'show' : 'hide' });
});
/* 播放页底行那两个外挂键：跟主页同一套动作 */
document.getElementById('npMiniBar')?.addEventListener('click', () => {
  const on = btnMiniBarEl ? btnMiniBarEl.getAttribute('aria-pressed') !== 'true' : true;
  btnMiniBarEl?.setAttribute('aria-pressed', String(on));
  send('mini-bar', { action: on ? 'show' : 'hide' });
});
document.getElementById('npDesktopLyric')?.addEventListener('click', (e) => {
  e.preventDefault();
  try { if (window.chrome && chrome.webview) chrome.webview.postMessage({ cmd: 'desktop-lyric' }); } catch (err) {}
});

/* 迷你播放器：窗口缩成紧凑一块，顺便收掉侧栏和首页那几行歌词 */
const btnMiniEl = document.getElementById('btnMini');
btnMiniEl?.addEventListener('click', () => {
  const on = !document.body.classList.contains('is-mini');
  document.body.classList.toggle('is-mini', on);
  setRail(on);
  send('window', { action: 'mini' });
});
$('#npClose').addEventListener('click', closeNp);
$('#npPlay').addEventListener('click', () => {
  if (!state.items.length) return send('open-folder');
  send('toggle');
});
$('#npPrev').addEventListener('click', () => send('prev'));
$('#npNext').addEventListener('click', () => send('next'));

/* NowPlaying 进度条拖动 */
const npSeek = $('#npSeek');
let npDragging = false;
const npSeekTo = (clientX) => {
  if (!state.durationMs) return;
  const r = npSeek.getBoundingClientRect();
  const ratio = Math.min(1, Math.max(0, (clientX - r.left) / r.width));
  armSeek(ratio * state.durationMs, true);   // 和主进度条同一套：拖动只预览，不发 seek
  npSnake?.setHead(ratio);   // 现在播放页拖进度时浪头跟手
  syncNowPlaying();
};
npSeek.addEventListener('pointerdown', (e) => {
  npDragging = true;
  npSeek.setPointerCapture(e.pointerId);
  npSeekTo(e.clientX);
});
npSeek.addEventListener('pointermove', (e) => { if (npDragging) npSeekTo(e.clientX); });
const npEndSeek = () => {
  if (!npDragging) return;
  npDragging = false;
  npSnake?.setHead(null);
  window.DMSeekMs(state.positionMs, true);
};
npSeek.addEventListener('pointerup', npEndSeek);
npSeek.addEventListener('pointercancel', npEndSeek);
window.addEventListener('pointerup', npEndSeek);

/* ---------- 队列抽屉 ---------- */
/* ---------- 曲目详情面板 ---------- */
const dPanel = $('#detailPanel');
const dBody = $('#dpBody');
let dpIndex = -1;
let dpOpenedAt = 0;

function renderDPanel() {
  const t = lib()[dpIndex];
  if (!t) { dBody.innerHTML = '<p class="empty">没有选中曲目。</p>'; return; }
  const bits = [t.format, t.sampleRate ? (t.sampleRate / 1000).toFixed(1) + ' kHz' : '',
    t.bits ? t.bits + ' bit' : '', t.bitrateKbps ? t.bitrateKbps + ' kbps' : ''].filter(Boolean);
  const cov = (dpIndex === state.index && state.cover) ? state.cover
    : (t.cover || coverCache.get(ckeyBig(dpIndex)) || '');
  // 详情面板的封面块有 156px 高，拿 96px 小图会糊，单独要一张大图（宿主大图档 720）
  if (!cov && Number.isFinite(dpIndex)) needCover(dpIndex, true, 720);
  /* 没封面就放应用 logo，不再退回首字母 */
  const coverHtml = cov
    ? `<div class="dp__cover"><img src="${cov}" alt="" /></div>`
    : `<div class="dp__cover dp__cover--ph"></div>`;
  dBody.innerHTML = `
    ${coverHtml}
    <h2 class="dp__title">${safe(t.title)}</h2>
    <p class="dp__sub">${safe(t.artist || '未知艺人')}${t.album ? ' · ' + safe(t.album) : ''}</p>
    <div class="dp__spec">${bits.map((s) => `<span class="dp__badge">${safe(s)}</span>`).join('')}</div>
    <div class="dp__rows">
      <div class="dp__row"><span>时长</span><b class="tnum">${fmt(t.durationMs || 0)}</b></div>
      <div class="dp__row"><span>格式</span><b>${safe((t.format || '—').toUpperCase())}</b></div>
      <div class="dp__row"><span>采样率</span><b class="tnum">${t.sampleRate ? (t.sampleRate / 1000).toFixed(1) + ' kHz' : '—'}</b></div>
      <div class="dp__row"><span>位深</span><b class="tnum">${t.bits ? t.bits + ' bit' : '—'}</b></div>
      <div class="dp__row"><span>码率</span><b class="tnum">${t.bitrateKbps ? t.bitrateKbps + ' kbps' : '—'}</b></div>
    </div>
    <div class="dp__label">文件位置<span>点一下复制</span></div>
    <div class="dp__path" title="点击复制路径">${safe(t.path || '—')}</div>
    <div class="dp__acts">
      <button class="btn btn--primary" data-act="dp-play">播放这首</button>
      <button class="btn" data-act="dp-reveal">在文件夹中显示</button>
      <button class="btn" data-act="dp-lyric">桌面歌词</button>
    </div>`;
}

function openDetail(i) {
  if (!Number.isFinite(i) || i < 0) return;
  dpIndex = i;
  dpOpenedAt = Date.now();
  dPanel.hidden = false;
  renderDPanel();
  requestAnimationFrame(() => dPanel.classList.add('is-open'));
}

function closeDetail() {
  if (dPanel.hidden) return;
  dPanel.classList.remove('is-open');
  setTimeout(() => { dPanel.hidden = true; }, 200);
}

if (dPanel) {
  /* 点到面板以外的地方就收起来（刚打开那一下不算，否则触发的按钮会反手把它关掉） */
  document.addEventListener('click', (e) => {
    if (dPanel.hidden) return;
    if (dPanel.contains(e.target)) return;
    if (Date.now() - dpOpenedAt < 300) return;
    closeDetail();
  });
  dBody.addEventListener('click', (e) => {
    /* 详情面板挂在 body 底下，不在 #viewRoot 子树里，
       viewRoot 那套 data-act 委托收不到，这里自己处理一遍 */
    const act = e.target.closest('[data-act]');
    if (act) {
      const a = act.dataset.act;
      if (a === 'open-ext') {
        const u = act.dataset.url;
        if (u) send('open-url', { url: u });
        return;
      }
      if (a === 'dp-play') { playIndices([dpIndex]); return closeDetail(); }
      if (a === 'dp-reveal') {
        const t = lib()[dpIndex];
        if (t && t.path) send('reveal-path', { path: t.path });
        return;
      }
      if (a === 'dp-lyric') { send('desktop-lyric'); return; }
    }
    if (!e.target.closest('.dp__path')) return;
    const p = lib()[dpIndex]?.path;
    if (!p) return;
    try { navigator.clipboard.writeText(p); e.target.closest('.dp__path').classList.add('is-copied'); } catch {}
  });
}

const qPanel = $('#queuePanel');
const qpList = $('#qpList');

function renderQPanel() {
  qpList.innerHTML = '';
  $('#qpCount').textContent = state.items.length ? `${state.items.length} 首` : '';
  state.items.forEach((item, i) => {
    const li = document.createElement('li');
    li.className = 'qrow' + (i === state.index ? ' is-current' : '');
    li.dataset.index = String(i);
    li.innerHTML = `
      <span class="qrow__cover cover qrow__cover--empty"></span>
      <span class="qrow__text">
        <span class="qrow__title"></span>
        <span class="qrow__artist"></span>
      </span>
      <span class="qrow__time tnum">${fmt(item.durationMs)}</span>`;
    li.querySelector('.qrow__title').textContent = item.title;
    li.querySelector('.qrow__artist').textContent = [item.artist, item.album].filter(Boolean).join(' · ');
    const cover = item.cover || item.thumb || (i === state.index ? lastCover : coverCache.get(ckeyQ(i)));
    const cn = li.querySelector('.qrow__cover');
    if (cover) {
      cn.style.backgroundImage = `url("${cover}")`;
      cn.classList.remove('qrow__cover--empty');
    } else {
      ensureCoverObserver().observe(li);
    }
    qpList.appendChild(li);
  });
}

let qpOpenedAt = 0;
const setQPanel = (open) => {
  qPanel.hidden = !open;
  if (open) { renderQPanel(); qpOpenedAt = Date.now(); }
};
$('#btnQueuePanel').addEventListener('click', () => setQPanel(qPanel.hidden));
{ const npq = $('#npQueueBtn'); if (npq) npq.addEventListener('click', () => setQPanel(qPanel.hidden)); }
qpList.addEventListener('click', (e) => {
  const row = e.target.closest('.qrow');
  if (row) { send('select', { value: Number(row.dataset.index) }); }
});
/* 点队列卡以外的任何地方都自动收起（刚打开那一下不算，否则触发它的按钮反手就关掉） */
document.addEventListener('click', (e) => {
  if (qPanel.hidden) return;
  if (qPanel.contains(e.target)) return;
  if (e.target.closest('#btnQueuePanel, #npQueueBtn')) return;
  if (Date.now() - qpOpenedAt < 200) return;
  setQPanel(false);
});

/* ---------- 状态同步挂钩 ---------- */
const _renderTrack = renderTrack;
renderTrack = function () {
  _renderTrack();
  syncNowPlaying();
  if (!qPanel.hidden) renderQPanel();
};
const _renderProgress = renderProgress;
renderProgress = function () {
  if (document.body.classList.contains('perf-lite')) return;
  _renderProgress();
  if (!npView.hidden) {
    const ratio = state.durationMs > 0 ? Math.min(1, state.positionMs / state.durationMs) : 0;
    $('#npSeekFill').style.width = `${ratio * 100}%`;
    $('#npSeekKnob').style.left = `${ratio * 100}%`;
    $('#npTimeNow').textContent = fmt(state.positionMs);
    $('#npTimeEnd').textContent = fmt(state.durationMs);
    npSnake?.kick();
  }
};

/* ---------- 键盘 ---------- */
window.addEventListener('keydown', (e) => {
  if (e.target.tagName === 'INPUT') return;
  if (e.key === 'Escape') {
    if (!qPanel.hidden) return setQPanel(false);
    if (dPanel && !dPanel.hidden) return closeDetail();
    if (!npView.hidden) return closeNp();
  }
  if (e.key === 'ArrowRight' && !npView.hidden) { e.preventDefault(); send('next'); }
  if (e.key === 'ArrowLeft' && !npView.hidden) { e.preventDefault(); send('prev'); }
});

paintView('home');
syncNowPlaying();


/* ==================================================================
   二级页面：音乐库 / 歌手 / 播放列表 / 电台 / 播客 / 设置 / 搜索
   ================================================================== */

state.library = state.library || [];

const safe = (s) => String(s ?? '')
  .replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/>/g, '&gt;').replace(/"/g, '&quot;');

/* 函数声明会被提升：启动首帧补封面时 state.library 还没回灌也能直接调用 */
function lib() {
  return state.library.length ? state.library : state.items;
}
const artistOf = (t) => (t.artist || '未知艺人').split(/[\/、,&]/)[0].trim() || '未知艺人';
const initial = (name) => (name || '?').trim().charAt(0).toUpperCase();

/* ---- 排序（音乐库表头 / 智能列表共用） ---- */
const SORT_KEYERS = {
  title: (t) => t.title || '',
  artist: (t) => artistOf(t),
  album: (t) => t.album || '',
  duration: (t) => t.durationMs || 0,
  format: (t) => t.format || '',
};
const SORT_NAME = { title: '歌名', artist: '艺人', album: '专辑', duration: '时长', format: '格式' };
/* 不改原数组，library 顺序（相当于「最近添加」）本身也是一种排序 */
function sortedBy(arr, key, dir = 1) {
  const pick = SORT_KEYERS[key];
  if (!pick) return arr.slice();
  const mul = dir < 0 ? -1 : 1;
  /* 「排序时忽略冠词」：开了就把 The / A / An 摘掉再比，B 里的 Beatles 不会掉到 T 里 */
  const norm = (v) => {
    const s = String(v);
    return window.DMExp && typeof v === 'string' ? DMExp.sortKey(s) : s;
  };
  return arr.slice().sort((a, b) => {
    const x = pick(a);
    const y = pick(b);
    if (typeof x === 'number' && typeof y === 'number') return (x - y) * mul;
    return norm(x).localeCompare(norm(y), 'zh-CN') * mul;
  });
}

let libSort = { key: '', dir: 1 };
try {
  const s = JSON.parse(localStorage.getItem('dm.libsort') || 'null');
  if (s && typeof s.key === 'string') libSort = { key: s.key, dir: s.dir < 0 ? -1 : 1 };
} catch {}
const libSorted = () => sortedBy(lib(), libSort.key, libSort.dir);
const saveLibSort = () => { try { localStorage.setItem('dm.libsort', JSON.stringify(libSort)); } catch {} };

function playIndices(indices) {
  if (!indices || !indices.length) return;
  send('queue', { indices });
}

/* ---- 曲目行 ---- */
function trackRow(t, i, opts = {}) {
  const abs = lib().indexOf(t);
  const on = liked.has(likeKey(t));
  /* 96px 缩略图跟着 library 消息一起下发，直接内联；以前一律留空框等 get-cover 往返，
     首屏那几百行就成一片纸飞机 */
  const cov = t.thumb
    ? `<span class="lrow__cover cover" style="background-image:url('${t.thumb}')"></span>`
    : '<span class="lrow__cover cover lrow__cover--empty"></span>';
  return `<li class="lrow" data-i="${i}" data-abs="${abs}" data-index="${abs}">
    <span class="lrow__idx tnum">${opts.num ?? i + 1}</span>
    ${cov}
    <span class="lrow__main">
      <span class="lrow__title">${safe(t.title)}</span>
      <span class="lrow__sub">${safe(t.artist || '未知艺人')}${t.album ? ' · ' + safe(t.album) : ''}</span>
    </span>
    <span class="lrow__album">${safe(t.album || '')}</span>
    <span class="lrow__time tnum">${fmt(t.durationMs || 0)}</span>
    <button class="lrow__act" data-addpl="${abs}" title="加入播放列表" aria-label="加入播放列表">
      <svg viewBox="0 0 24 24"><path d="M12 6v12M6 12h12"/></svg>
    </button>
    <button class="lrow__act" data-toqueue="${abs}" title="推荐到播放队列" aria-label="推荐到播放队列">
      <svg viewBox="0 0 24 24"><path d="M4 7h8M4 12h8M4 17h5"/><path d="M17 6v9M13.8 12.2 17 15.4l3.2-3.2"/></svg>
    </button>
    <button class="lrow__act lrow__like${on ? ' is-on' : ''}" data-like="${abs}" title="喜欢" aria-label="喜欢">
      <svg viewBox="0 0 24 24"><path d="M12 20s-7-4.4-7-9a4 4 0 0 1 7-2.6A4 4 0 0 1 19 11c0 4.6-7 9-7 9z"/></svg>
    </button>
    <button class="lrow__more" data-detail="${abs}" title="曲目详情">···</button>
  </li>`;
}

function trackList(items, opts = {}) {
  const rows = items.map((t, i) => trackRow(t, i, { num: opts.num ? i + 1 : i + 1 })).join('');
  return `<ul class="llist" data-list="${opts.key || ''}">${rows}</ul>`;
}

/* ---- 行内两颗按钮：加入播放列表 / 收藏 ---- */
function toggleRowLike(abs, btn) {
  const t = lib()[abs];
  if (!t) return;
  const k = likeKey(t);
  if (!k) return;
  if (liked.has(k)) liked.delete(k); else liked.add(k);
  try { localStorage.setItem('dm.liked', JSON.stringify([...liked])); } catch {}
  const on = liked.has(k);
  if (btn) btn.classList.toggle('is-on', on);
  if (state.track && likeKey(state.track) === k) paintLike();
  modeToast(on ? '已加入我喜欢的音乐' : '已取消喜欢');
}

const plMenuNode = () => {
  let el = document.getElementById('plMenu');
  if (el) return el;
  el = document.createElement('div');
  el.id = 'plMenu';
  el.className = 'plmenu';
  el.hidden = true;
  document.body.appendChild(el);
  el.addEventListener('click', (e) => {
    const b = e.target.closest('[data-pl-target]');
    if (!b) return;
    e.stopPropagation();
    const t = lib()[Number(el.dataset.abs)];
    const target = b.dataset.plTarget;
    closePlMenu();
    if (!t) return;
    const key = `${t.title}||${t.artist || ''}`;
    const pls = loadPl();
    if (target === 'new') {
      const name = window.prompt('新播放列表名字', `新列表 ${pls.length + 1}`);
      if (!name) return;
      pls.push({ name, keys: [key] });
      savePl(pls);
      modeToast(`已新建「${name}」并加入`);
      return;
    }
    const pl = pls[Number(target)];
    if (!pl) return;
    if (pl.keys.includes(key)) { modeToast(`「${pl.name}」里已经有了`); return; }
    pl.keys.push(key);
    savePl(pls);
    modeToast(`已加入「${pl.name}」`);
  });
  return el;
};

function openPlMenu(abs, anchor) {
  const t = lib()[abs];
  if (!t) return;
  const el = plMenuNode();
  if (!el.hidden && el.dataset.abs === String(abs)) { closePlMenu(); return; }
  el.dataset.abs = String(abs);
  const pls = loadPl();
  el.innerHTML = '<b>加入播放列表</b>'
    + (pls.length
      ? pls.map((p, i) => `<button data-pl-target="${i}"><span>${safe(p.name)}</span><small>${p.keys.length} 首</small></button>`).join('')
      : '<p class="plmenu__empty">还没有播放列表</p>')
    + '<button data-pl-target="new" class="plmenu__new"><span>＋ 新建播放列表</span></button>';
  el.hidden = false;
  positionMenu(el, anchor);
}

function closePlMenu() {
  const el = document.getElementById('plMenu');
  if (el) el.hidden = true;
}

/* ---- 排序菜单：音乐库和播放队列共用一套 ---- */
const SORT_MENU_FIELDS = [
  { key: 'title', name: '标题' },
  { key: 'artist', name: '艺人' },
  { key: 'album', name: '专辑' },
  { key: 'duration', name: '时长' },
  { key: 'format', name: '格式' },
];

function positionMenu(el, anchor) {
  const r = anchor.getBoundingClientRect();
  const w = el.offsetWidth;
  const h = el.offsetHeight;
  let left = Math.min(r.right - w, window.innerWidth - w - 12);
  let top = r.bottom + 6;
  if (top + h > window.innerHeight - 12) top = r.top - h - 6;
  el.style.left = `${Math.max(12, left)}px`;
  el.style.top = `${Math.max(12, Math.min(top, window.innerHeight - h - 12))}px`;
}

const sortMenuNode = () => {
  let el = document.getElementById('sortMenu');
  if (el) return el;
  el = document.createElement('div');
  el.id = 'sortMenu';
  el.className = 'plmenu sortmenu';
  el.hidden = true;
  document.body.appendChild(el);
  el.addEventListener('click', (e) => {
    const b = e.target.closest('[data-sort-key]');
    if (!b) return;
    e.stopPropagation();
    if (typeof el._pick === 'function') el._pick(b.dataset.sortKey);
  });
  return el;
};

function closeSortMenu() {
  const el = document.getElementById('sortMenu');
  if (el) el.hidden = true;
}

function openSortMenu(anchor, current, onPick, opts = {}) {
  const el = sortMenuNode();
  const cur = current || { key: '', dir: 1 };
  el.dataset.anchor = anchor.id || 'x';
  el.innerHTML = `<b>${opts.title || '自定义排序'}</b>`
    + (opts.allowDefault
      ? `<button data-sort-key=""><span>默认顺序</span>${cur.key ? '' : '<small>当前</small>'}</button>`
      : '')
    + SORT_MENU_FIELDS.map((f) => {
      const on = cur.key === f.key;
      return `<button data-sort-key="${f.key}"><span>${f.name}</span>${on ? `<small>${cur.dir > 0 ? '↑ 升序' : '↓ 降序'}</small>` : ''}</button>`;
    }).join('')
    + '<p class="plmenu__empty">点当前项可切升降序</p>';
  el._pick = (key) => {
    const dir = !key ? 1 : (cur.key === key && cur.dir > 0 ? -1 : 1);
    closeSortMenu();
    onPick(key, dir);
  };
  el.hidden = false;
  positionMenu(el, anchor);
}

document.addEventListener('click', (e) => {
  const el = document.getElementById('plMenu');
  if (el && !el.hidden && !el.contains(e.target) && !e.target.closest('[data-addpl]')) closePlMenu();
  const sm = document.getElementById('sortMenu');
  if (sm && !sm.hidden && !sm.contains(e.target)
    && !e.target.closest('[data-act="lib-sort"]') && !e.target.closest('#queueSortBtn')) closeSortMenu();
});
document.addEventListener('keydown', (e) => {
  if (e.key === 'Escape') { closePlMenu(); closeSortMenu(); }
});

/* ---- 各视图 ---- */
function viewLibrary() {
  const all = lib();
  const items = libSorted();
  const albums = new Set(all.map((t) => t.album).filter(Boolean));
  const mark = (k) => (libSort.key === k ? (libSort.dir > 0 ? ' ↑' : ' ↓') : '');
  const th = (k) => `class="sortable${libSort.key === k ? ' is-sorted' : ''}" data-sort="${k}" title="按${SORT_NAME[k]}排序"`;
  return `
    <header class="vhead">
      <div>
        <h1>音乐库</h1>
        <p class="vhead__meta">${all.length} 首曲目 · ${albums.size} 张专辑${libSort.key ? ` · 按${SORT_NAME[libSort.key]}${libSort.dir > 0 ? '升序' : '降序'}` : ''}</p>
      </div>
      <div class="vhead__actions">
        <button class="btn btn--primary" data-act="play-lib">播放全部</button>
        <button class="btn" data-act="shuffle-lib">随机播放</button>
        <button class="btn btn--sort" data-act="lib-sort">
          <svg viewBox="0 0 24 24"><path d="M6 7v10M6 17l-2.6-2.6M6 17l2.6-2.6"/><path d="M12 8h7M12 12h5M12 16h3"/></svg>
          <span>${libSort.key ? `按${SORT_NAME[libSort.key]}${libSort.dir > 0 ? '↑' : '↓'}` : '自定义排序'}</span>
        </button>
        <button class="btn" data-act="scan">添加文件夹</button>
      </div>
    </header>
    <div class="lhead"><span>#</span><span></span><span ${th('title')}>标题${mark('title')}</span><span ${th('album')}>专辑${mark('album')}</span><span ${th('duration')}>时长${mark('duration')}</span></div>
    ${trackList(items, { key: 'lib' })}`;
}

function viewArtists() {
  const map = new Map();
  lib().forEach((t, i) => {
    const a = artistOf(t);
    if (!map.has(a)) map.set(a, []);
    map.get(a).push(i);
  });
  const cards = [...map.entries()]
    .sort((x, y) => y[1].length - x[1].length)
    .map(([name, idx]) => `
      <button class="acard" data-artist="${safe(name)}">
        <span class="acard__ava">${safe(initial(name))}</span>
        <span class="acard__meta"><b>${safe(name)}</b><small>${idx.length} 首</small></span>
      </button>`).join('');
  return `
    <header class="vhead">
      <div><h1>歌手</h1><p class="vhead__meta">${map.size} 位歌手</p></div>
    </header>
    <div class="acards">${cards}</div>`;
}

function viewArtist(name) {
  const items = lib();
  const hits = items.map((t, i) => ({ t, i })).filter((x) => artistOf(x.t) === name);
  return `
    <header class="vhead">
      <button class="btn btn--ghost" data-act="nav:artists">← 全部歌手</button>
      <div class="vhead__grow">
        <h1>${safe(name)}</h1>
        <p class="vhead__meta">${hits.length} 首曲目</p>
      </div>
      <div class="vhead__actions">
        <button class="btn btn--primary" data-act="play-artist" data-name="${safe(name)}">播放全部</button>
      </div>
    </header>
    ${trackList(hits.map((x) => x.t), { key: 'artist' })}`;
}

/* ---- 已喜欢 / 最近播放 ---- */
const RECENT_KEY = 'dm.recent';
const RECENT_MAX = 120;
let recentList = [];
try {
  const raw = JSON.parse(localStorage.getItem(RECENT_KEY) || '[]');
  if (Array.isArray(raw)) recentList = raw.filter((x) => x && x.key);
} catch { recentList = []; }

let lastRecentKey = '';
let lastRecentAt = 0;
/* 记一条播放历史。同一首 30 秒内反复触发（状态轮询、重开面板）不重复记。 */
function notePlayed(t) {
  if (!t || !t.title) return;
  const key = `${t.title}||${t.artist || ''}`;
  const now = Date.now();
  if (key === lastRecentKey && now - lastRecentAt < 30000) return;
  lastRecentKey = key;
  lastRecentAt = now;
  recentList = recentList.filter((x) => x.key !== key);
  recentList.unshift({ key, title: t.title, artist: t.artist || '', album: t.album || '', at: now });
  if (recentList.length > RECENT_MAX) recentList.length = RECENT_MAX;
  try { localStorage.setItem(RECENT_KEY, JSON.stringify(recentList)); } catch {}
}
window.DMRecentCount = () => recentList.length;
window.DMLikedCount = () => liked.size;

const likedTracks = () => lib().filter((t) => liked.has(`${t.title}||${t.artist || ''}`));
const recentTracks = () => recentList
  .map((r) => lib().find((t) => `${t.title}||${t.artist || ''}` === r.key))
  .filter(Boolean);

const relTime = (ts) => {
  const d = (Date.now() - ts) / 1000;
  if (d < 60) return '刚刚';
  if (d < 3600) return `${Math.floor(d / 60)} 分钟前`;
  if (d < 86400) return `${Math.floor(d / 3600)} 小时前`;
  if (d < 86400 * 30) return `${Math.floor(d / 86400)} 天前`;
  return new Date(ts).toLocaleDateString('zh-CN');
};

function viewLiked() {
  const items = likedTracks();
  return `
    <header class="vhead">
      <button class="btn btn--ghost" data-act="nav:playlists">← 全部播放列表</button>
      <div class="vhead__grow"><h1>已喜欢的曲目</h1><p class="vhead__meta">${items.length} 首曲目</p></div>
      ${items.length ? '<div class="vhead__actions"><button class="btn btn--primary" data-act="play-liked">播放</button></div>' : ''}
    </header>
    ${items.length ? trackList(items, { key: 'liked' })
      : '<p class="empty">还没有喜欢的曲目。播放时点播放条上的心形，添加过的歌都会出现在这里。</p>'}`;
}

function viewRecent() {
  const rows = recentList
    .map((r, i) => ({ r, t: lib().find((x) => `${x.title}||${x.artist || ''}` === r.key) }))
    .filter((x) => x.t);
  const list = rows.map(({ r, t }, i) => {
    const abs = lib().indexOf(t);
    return `<li class="lrow" data-i="${i}" data-index="${abs}">
      <span class="lrow__idx tnum">${i + 1}</span>
      <span class="lrow__cover cover lrow__cover--empty"></span>
      <span class="lrow__main">
        <span class="lrow__title">${safe(t.title)}</span>
        <span class="lrow__sub">${safe(t.artist || '未知艺人')}${t.album ? ' · ' + safe(t.album) : ''}</span>
      </span>
      <span class="lrow__album">${relTime(r.at)}</span>
      <span class="lrow__time tnum">${fmt(t.durationMs || 0)}</span>
      <button class="lrow__more" data-detail="${abs}" title="曲目详情">···</button>
    </li>`;
  }).join('');
  return `
    <header class="vhead">
      <button class="btn btn--ghost" data-act="nav:playlists">← 全部播放列表</button>
      <div class="vhead__grow"><h1>最近播放</h1><p class="vhead__meta">${rows.length} 首曲目</p></div>
      ${rows.length ? '<div class="vhead__actions"><button class="btn" data-act="recent-clear">清空记录</button></div>' : ''}
    </header>
    ${rows.length ? `<ul class="llist" data-list="recent">${list}</ul>`
      : '<p class="empty">还没有播放记录。随便放一首，这里就会留下痕迹。</p>'}`;
}

/* ---- 智能播放列表：写几条规则，列表自己长出来 ----
   rules 里一条 = {field, op, value}；match=all 是「并且」，any 是「或者」。
   sort/dir 决定最终顺序，跟音乐库表头排序用同一套 key。 */
const SMART_KEY = 'dm.smartlists';
const loadSmart = () => {
  try {
    const v = JSON.parse(localStorage.getItem(SMART_KEY) || '[]');
    return Array.isArray(v) ? v.filter((x) => x && x.name) : [];
  } catch { return []; }
};
const saveSmart = (v) => { try { localStorage.setItem(SMART_KEY, JSON.stringify(v)); } catch {} };

const SMART_FIELDS = [
  ['title', '歌名'],
  ['artist', '艺人'],
  ['album', '专辑'],
  ['format', '格式'],
  ['duration', '时长'],
  ['liked', '已喜欢'],
  ['lossless', '无损'],
];
const SMART_OPS = {
  text: [['contains', '包含'], ['not', '不包含'], ['is', '等于']],
  num: [['gt', '大于'], ['lt', '小于']],
  none: [],
};
const opListOf = (field) => (field === 'duration' ? SMART_OPS.num
  : (field === 'liked' || field === 'lossless') ? SMART_OPS.none
  : SMART_OPS.text);

const isLossless = (t) => /flac|wav|aiff/i.test(t.format || '') || (t.bits || 0) >= 16;

function ruleHit(t, r) {
  const v = String(r.value ?? '').trim().toLowerCase();
  const src = (x) => String(x || '').toLowerCase();
  switch (r.field) {
    case 'title':
    case 'artist':
    case 'album':
    case 'format': {
      const s = src(r.field === 'artist' ? (t.artist || '') : t[r.field]);
      if (!v) return true;
      if (r.op === 'not') return !s.includes(v);
      if (r.op === 'is') return s === v;
      return s.includes(v);
    }
    case 'duration': {
      const m = (t.durationMs || 0) / 60000;
      const n = Number(v);
      if (!isFinite(n)) return true;
      return r.op === 'lt' ? m < n : m > n;
    }
    case 'liked':
      return liked.has(`${t.title}||${t.artist || ''}`);
    case 'lossless':
      return isLossless(t);
    default:
      return true;
  }
}

function smartTracks(def) {
  const rules = (def.rules || []).filter((r) => r && r.field);
  const base = lib();
  if (!rules.length) return sortedBy(base, def.sort, def.dir === 'desc' ? -1 : 1);
  const hit = (t) => {
    const rs = rules.map((r) => ruleHit(t, r));
    return def.match === 'any' ? rs.some(Boolean) : rs.every(Boolean);
  };
  return sortedBy(base.filter(hit), def.sort, def.dir === 'desc' ? -1 : 1);
}

const smartRuleText = (def) => {
  const rules = (def.rules || []).filter((r) => r && r.field);
  const nameOf = (f) => (SMART_FIELDS.find((x) => x[0] === f) || [f, f])[1];
  const ops = [].concat(SMART_OPS.text, SMART_OPS.num);
  const part = rules.map((r) => {
    const f = nameOf(r.field);
    if (r.field === 'liked') return '已喜欢';
    if (r.field === 'lossless') return '无损';
    const op = (ops.find((x) => x[0] === r.op) || ['', '包含'])[1];
    return `${f}${op}“${r.value || ''}”`;
  });
  const body = part.length ? part.join(def.match === 'any' ? ' 或 ' : ' 且 ') : '全部曲目';
  return `${body}${def.sort ? ` · 按${SORT_NAME[def.sort] || def.sort}${def.dir === 'desc' ? '降序' : '升序'}` : ''}`;
};

let smartDraft = null;

function viewSmart(i) {
  const def = loadSmart()[i];
  if (!def) return '<p class="empty">这个智能列表已经不在了。</p>';
  const items = smartTracks(def);
  return `
    <header class="vhead">
      <button class="btn btn--ghost" data-act="nav:playlists">← 全部播放列表</button>
      <div class="vhead__grow">
        <h1>${safe(def.name)}</h1>
        <p class="vhead__meta">智能列表 · ${items.length} 首 · ${safe(smartRuleText(def))}</p>
      </div>
      <div class="vhead__actions">
        <button class="btn" data-smart-edit="${i}">编辑规则</button>
        ${items.length ? `<button class="btn btn--primary" data-act="play-smart" data-i="${i}">播放</button>` : ''}
      </div>
    </header>
    ${items.length
      ? `<ul class="llist" data-list="smart" data-si="${i}">${items.map((t, k) => trackRow(t, k)).join('')}</ul>`
      : '<p class="empty">没有曲目符合这套规则。改一条规则试试。</p>'}`;
}

function viewSmartEdit() {
  const d = smartDraft || { name: '', match: 'all', rules: [{ field: 'artist', op: 'contains', value: '' }], sort: 'title', dir: 'asc' };
  const rules = d.rules || [];
  const opSel = (r, ri) => {
    const ops = opListOf(r.field);
    if (!ops.length) return '<span class="srule__none">—</span>';
    return `<select data-f="op" data-ri="${ri}">${ops.map(([v, n]) => `<option value="${v}"${r.op === v ? ' selected' : ''}>${n}</option>`).join('')}</select>`;
  };
  const valueBox = (r, ri) => {
    if (r.field === 'liked' || r.field === 'lossless') return '<span class="srule__none">不用填</span>';
    const ph = r.field === 'duration' ? '分钟数，比如 4' : '文字';
    return `<input data-f="value" data-ri="${ri}" value="${safe(r.value || '')}" placeholder="${ph}" />`;
  };
  return `
    <header class="vhead">
      <button class="btn btn--ghost" data-act="nav:playlists">← 全部播放列表</button>
      <div class="vhead__grow"><h1>${d.id ? '编辑智能列表' : '新建智能列表'}</h1><p class="vhead__meta">规则改了列表就跟着变，不用手动维护</p></div>
      <div class="vhead__actions">
        <button class="btn btn--primary" data-act="smart-save">保存</button>
        <button class="btn" data-act="nav:playlists">取消</button>
      </div>
    </header>

    <section class="sgroup">
      <h2>名称</h2>
      <input class="sinput" data-f="name" value="${safe(d.name || '')}" placeholder="比如：深夜手风琴 / 无损老歌" />
    </section>

    <section class="sgroup">
      <h2>规则</h2>
      <div class="srow"><span>匹配方式</span>
        <div class="seg">
          <button class="seg__btn ${d.match !== 'any' ? 'is-on' : ''}" data-act="smart-match:all">全部满足</button>
          <button class="seg__btn ${d.match === 'any' ? 'is-on' : ''}" data-act="smart-match:any">满足任一</button>
        </div>
      </div>
      ${rules.map((r, ri) => `
        <div class="srule" data-ri="${ri}">
          <select data-f="field" data-ri="${ri}">
            ${SMART_FIELDS.map(([v, n]) => `<option value="${v}"${r.field === v ? ' selected' : ''}>${n}</option>`).join('')}
          </select>
          ${opSel(r, ri)}
          ${valueBox(r, ri)}
          <button class="srule__del" data-smart-delrule="${ri}" title="删掉这条">✕</button>
        </div>`).join('')}
      <div class="srow"><span></span><button class="btn" data-act="smart-addrule">＋ 添加一条规则</button></div>
    </section>

    <section class="sgroup">
      <h2>排序</h2>
      <div class="srow"><span>按</span>
        <div class="seg seg--wrap">
          ${[['', '不排序'], ['title', '歌名'], ['artist', '艺人'], ['album', '专辑'], ['duration', '时长'], ['format', '格式']]
            .map(([v, n]) => `<button class="seg__btn ${(d.sort || '') === v ? 'is-on' : ''}" data-act="smart-sort:${v}">${n}</button>`).join('')}
        </div>
      </div>
      <div class="srow"><span>方向</span>
        <div class="seg">
          <button class="seg__btn ${d.dir !== 'desc' ? 'is-on' : ''}" data-act="smart-dir:asc">升序</button>
          <button class="seg__btn ${d.dir === 'desc' ? 'is-on' : ''}" data-act="smart-dir:desc">降序</button>
        </div>
      </div>
    </section>

    <section class="sgroup">
      <h2>预览</h2>
      <p class="smart-preview" id="smartPreview"></p>
    </section>`;
}

/* 预览只更新文字，不重画整页，敲字时输入框不会掉焦点 */
function updateSmartPreview() {
  const box = document.getElementById('smartPreview');
  if (!box || !smartDraft) return;
  const items = smartTracks(smartDraft);
  box.innerHTML = items.length
    ? `<b>${items.length}</b> 首命中：${items.slice(0, 6).map((t) => safe(t.title)).join(' · ')}${items.length > 6 ? ' …' : ''}`
    : '一条都没命中，放宽点规则试试。';
}

/* ---- 播放列表 ---- */
const PL_KEY = 'dm.playlists';
const loadPl = () => {
  try { return JSON.parse(localStorage.getItem(PL_KEY) || '[]'); } catch { return []; }
};
const savePl = (v) => {
  try { localStorage.setItem(PL_KEY, JSON.stringify(v)); } catch {}
};

function viewPlaylists() {
  const pls = loadPl();
  const favCount = likedTracks().length;
  const recentCount = recentList.filter((r) => lib().some((t) => `${t.title}||${t.artist || ''}` === r.key)).length;
  const smart = `
    <div class="pcards pcards--smart">
      <button class="pcard" data-smart="liked">
        <span class="pcard__art pcard__art--icon">
          <svg viewBox="0 0 24 24"><path d="M12 20s-7-4.4-7-9a4 4 0 0 1 7-2.6A4 4 0 0 1 19 11c0 4.6-7 9-7 9z"/></svg>
        </span>
        <span class="acard__meta"><b>已喜欢的曲目</b><small>${favCount} 首曲目</small></span>
      </button>
      <button class="pcard" data-smart="recent">
        <span class="pcard__art pcard__art--icon">
          <svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="8"/><path d="M12 8v4l2.6 1.8"/></svg>
        </span>
        <span class="acard__meta"><b>最近播放</b><small>${recentCount} 首曲目</small></span>
      </button>
    </div>`;
  const cards = pls.map((p, i) => `
    <button class="pcard" data-pl="${i}">
      <span class="pcard__art pcard__art--mono">${safe((p.name || '·').trim().slice(0, 1))}</span>
      <span class="acard__meta"><b>${safe(p.name)}</b><small>${p.keys.length} 首</small></span>
      <span class="pcard__del" data-del="${i}" title="删除">✕</span>
    </button>`).join('');
  const smartDefs = loadSmart();
  const smartCards = smartDefs.map((s, i) => `
    <button class="pcard" data-smart-card="${i}">
      <span class="pcard__art pcard__art--icon pcard__art--smart">
        <svg viewBox="0 0 24 24"><path d="M4 6h16M7 12h10M10 18h4"/></svg>
      </span>
      <span class="acard__meta"><b>${safe(s.name)}</b><small>智能 · ${smartTracks(s).length} 首</small></span>
      <span class="pcard__del" data-smart-del="${i}" title="删除">✕</span>
    </button>`).join('');
  return `
    <header class="vhead">
      <div><h1>播放列表</h1><p class="vhead__meta">${pls.length} 个自建列表 · ${smartDefs.length} 个智能列表 · 2 个自动列表</p></div>
      <div class="vhead__actions">
        <button class="btn btn--primary" data-act="pl-new">新建播放列表</button>
        <button class="btn" data-act="smart-new">新建智能列表</button>
        <button class="btn" data-act="pl-from-queue">把当前队列存为列表</button>
      </div>
    </header>
    ${smart}
    <h2 class="vsec">智能列表</h2>
    ${smartDefs.length ? `<div class="pcards">${smartCards}</div>`
      : '<p class="empty">还没有智能列表。设几条规则（比如「艺人包含 手风琴」+「无损」），它会自己把歌收进来。</p>'}
    <h2 class="vsec">我的列表</h2>
    ${pls.length ? `<div class="pcards">${cards}</div>` : '<p class="empty">还没有自建播放列表。点右上角新建，或在音乐库里把喜欢的歌加进来。</p>'}`;
}

function viewPlaylist(i) {
  const pls = loadPl();
  const pl = pls[i];
  if (!pl) return '<p class="empty">这个播放列表已经不在了。</p>';
  const items = lib();
  const picked = pl.keys.map((k) => items.find((t) => `${t.title}||${t.artist || ''}` === k)).filter(Boolean);
  return `
    <header class="vhead">
      <button class="btn btn--ghost" data-act="nav:playlists">← 全部播放列表</button>
      <div class="vhead__grow"><h1>${safe(pl.name)}</h1><p class="vhead__meta">${picked.length} 首</p></div>
      <div class="vhead__actions"><button class="btn btn--primary" data-act="play-pl" data-pl="${i}">播放</button></div>
    </header>
    ${picked.length ? trackList(picked, { key: 'pl' }) : '<p class="empty">列表是空的。</p>'}`;
}

/* ---- 电台（本地：按专辑/歌手起播，不是网络电台） ---- */
function viewRadio() {
  const items = lib();
  const albums = [...new Set(items.map((t) => t.album).filter(Boolean))].slice(0, 8);
  const artists = [...new Set(items.map((t) => artistOf(t)))].slice(0, 8);
  const mk = (title, sub, attr, kind) => `
    <button class="rcard" ${attr}>
      <span class="rcard__art rcard__art--icon">${kind === 'artist'
        ? '<svg viewBox="0 0 24 24"><circle cx="12" cy="8" r="3.4"/><path d="M4.9 19.6c.8-3.4 3.8-5.3 7.1-5.3s6.3 1.9 7.1 5.3"/></svg>'
        : '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="8.2"/><circle cx="12" cy="12" r="2"/></svg>'}</span>
      <b>${safe(title)}</b><small>${safe(sub)}</small>
    </button>`;
  return `
    <header class="vhead">
      <div><h1>电台</h1><p class="vhead__meta">从你的曲库里生成，不连网</p></div>
      <div class="vhead__actions"><button class="btn btn--primary" data-act="radio-all">随便听听</button></div>
    </header>
    <h2 class="vsec">专辑电台</h2>
    <div class="rcards">${albums.map((a) => mk(a, `${items.filter((t) => t.album === a).length} 首`, `data-radio-album="${safe(a)}"`, 'album')).join('') || '<p class="empty">曲库里还没有专辑信息。</p>'}</div>
    <h2 class="vsec">歌手电台</h2>
    <div class="rcards">${artists.map((a) => mk(a, `${items.filter((t) => artistOf(t) === a).length} 首`, `data-radio-artist="${safe(a)}"`, 'artist')).join('')}</div>`;
}

/* ---- 播客（本地长音频） ---- */
function viewPodcast() {
  const long = lib().filter((t) => (t.durationMs || 0) >= 15 * 60 * 1000);
  return `
    <header class="vhead">
      <div><h1>播客</h1><p class="vhead__meta">曲库里 15 分钟以上的长音频，共 ${long.length} 条</p></div>
    </header>
    ${long.length ? trackList(long, { key: 'pod' })
      : `<div class="emptybox">
          <p class="empty">曲库里还没有长音频。把一个讲座 / 有声书文件夹加进来，这里会自动收。</p>
          <button class="btn btn--primary" data-act="open-files">添加文件夹</button>
        </div>`}`;
}

/* ---- 设置 ---- */
function viewSettings() {
  const isLight = document.body.classList.contains('light');
  const railOff = document.body.classList.contains('rail-collapsed');
  const uiSz = Object.assign(uiSizeNow(), { railDef: railDefaultW() });
  return `
    <header class="vhead"><div><h1>设置</h1><p class="vhead__meta">左边选一类，右边只显示这一类</p></div></header>

    <div class="ssetwrap">
      <nav class="ssetnav" id="setNav">
        <button class="ssetnav__b" data-sgbtn="look">外观</button>
        <button class="ssetnav__b" data-sgbtn="lyric">歌词</button>
        <button class="ssetnav__b" data-sgbtn="play">播放</button>
        <button class="ssetnav__b" data-sgbtn="ui">界面</button>
        <button class="ssetnav__b" data-sgbtn="system">系统</button>
        <button class="ssetnav__b" data-sgbtn="library">曲库</button>
        <button class="ssetnav__b" data-sgbtn="about">关于</button>
      </nav>
      <div class="ssetpane" id="setPane">

    <section class="sgroup" data-sg="look">
      <h2>外观</h2>
      <p class="snote">先选整套界面风格，再挑材质方案与配色。材质管浓淡、模糊、遮罩强度、浮起高度；配色管主题底色、强调色和配色预设。选「全透明」时以桌面透明优先。</p>
      ${window.DMStyle ? window.DMStyle.render() : ''}
      ${window.DMProfile ? window.DMProfile.render() : ''}
      <div class="srow"><span>明暗</span>
        <div class="seg">
          <button class="seg__btn ${isLight ? '' : 'is-on'}" data-act="theme:dark">深色</button>
          <button class="seg__btn ${isLight ? 'is-on' : ''}" data-act="theme:light">浅色</button>
        </div>
      </div>
      <div class="srow"><span>左侧导航栏</span>
        <div class="seg">
          <button class="seg__btn ${railOff ? '' : 'is-on'}" data-act="rail:show">展开</button>
          <button class="seg__btn ${railOff ? 'is-on' : ''}" data-act="rail:hide">收起</button>
        </div>
      </div>
      ${window.DMExp ? `<div class="ssub">对比度 · 视觉特效 · 缩放</div>${DMExp.rows('appearance')}` : ''}
    </section>

    <section class="sgroup" data-sg="lyric">
      <h2>歌词</h2>
      <p class="snote">首页中间那几行歌词怎么对齐。整块的位置不动，只是行内文字靠哪一边；换歌、切主题都不会把这条设置冲掉。</p>
      <div class="srow"><span>对齐方式</span>
        <div class="seg">
          <button class="seg__btn ${lyricAlign === 'left' ? 'is-on' : ''}" data-act="lyric-align:left">靠左</button>
          <button class="seg__btn ${lyricAlign === 'center' ? 'is-on' : ''}" data-act="lyric-align:center">居中</button>
          <button class="seg__btn ${lyricAlign === 'right' ? 'is-on' : ''}" data-act="lyric-align:right">靠右</button>
        </div>
      </div>
      ${window.DMExp ? `<div class="ssub">全屏歌词 · 卡拉OK · 演唱行颜色</div>${DMExp.rows('lyric')}` : ''}
    </section>

    <div class="ssetblock" data-sg="lyric">${window.DMLyricSource ? window.DMLyricSource.render() : ''}</div>

    <section class="sgroup" data-sg="ui">
      <h2>界面尺寸</h2>
      <p class="snote">播放栏默认横贯整窗，两边各留 12px；左栏底边直接落在播放条上沿，两者同一底色，中间不再露出底色亮线。播放栏往左拖更窄、往右拖更长，拖窄时它会自己让位（先收音量数字，再收音量条和次要按钮，最后才收封面），按钮不会叠在一起。</p>
      <div class="srow"><span>侧栏宽度</span>
        <input type="range" id="uiRailW" class="srange" min="56" max="160" step="1" value="${uiSz.rail > 0 ? uiSz.rail : uiSz.railDef}" />
        <b class="tnum" id="uiRailWNum">${uiSz.rail > 0 ? uiSz.rail + 'px' : '默认 ' + uiSz.railDef + 'px'}</b></div>
      <div class="srow"><span>播放栏宽度</span>
        <input type="range" id="uiWMax" class="srange" min="640" max="1400" step="10" value="${uiSz.wmax}" />
        <b class="tnum" id="uiWMaxNum">${uiSz.wmax}px</b></div>
      <div class="srow"><span>播放栏厚度</span>
        <input type="range" id="uiPh" class="srange" min="64" max="140" step="2" value="${uiSz.ph}" />
        <b class="tnum" id="uiPhNum">${uiSz.ph}px</b></div>
      <div class="srow"><span>改乱了</span>
        <button class="btn btn--ghost" data-act="ui-size-reset">恢复默认尺寸</button></div>
    </section>

    <section class="sgroup" data-sg="ui">
      <h2>侧边栏按钮</h2>
      <p class="snote">按住一行往下拖就能换位置；右边的眼睛决定它在侧栏露不露面。那条"分组线"也能拖，它会决定线以上用实心按钮、线以下用淡色按钮。侧栏上不能直接拖，故意放在这里，免得平时手一滑就把顺序碰乱。</p>
      <div class="railedit" id="railEdit">${railRowsHtml()}</div>
      <div class="srow"><span>改乱了</span>
        <button class="btn btn--ghost" data-act="rail-reset">恢复默认顺序</button>
      </div>
    </section>

    <section class="sgroup" data-sg="look">
      <div class="sgroup__head">
        <h2>配色</h2>
        <div class="seg seg--wrap">
          <button class="seg__btn ${accentFrom === 'bg' ? 'is-on' : ''}" data-act="accent-from:bg">跟随背景</button>
          <button class="seg__btn ${accentFrom === 'theme' ? 'is-on' : ''}" data-act="accent-from:theme">跟随主题</button>
          <button class="seg__btn ${accentFrom === 'cover' ? 'is-on' : ''}" data-act="accent-from:cover">跟随专辑封面</button>
          <button class="seg__btn ${accentFrom === 'custom' ? 'is-on' : ''}" data-act="accent-from:custom">自定义强调色</button>
        </div>
      </div>
      <p class="snote">这一节只管<b>按钮主题色</b>：按钮、进度条、当前行歌词、选中描边、输入框聚焦环，全都吃这一支色。<b>「跟随背景」</b>是默认档——背景是预设色板就直接用那套配好的按钮色，背景是封面/自定义就照着那支色算，你换背景它自己跟着换，不用来回点。「跟随主题」读 ${window.DMTheme ? window.DMTheme.list.length : 0} 套色卡自带的强调色，「自定义强调色」只跟滑杆有关、与封面背景都无关。</p>
      <div class="accent-custom" id="accentCustom"${accentFrom === 'custom' ? '' : ' hidden'}>
        <div class="accent-custom__row">
          <span class="accent-custom__lab">色相</span>
          <input type="range" id="acHue" class="srange" min="0" max="360" step="1" value="${customAccent.h}" />
          <span class="accent-custom__lab">饱和</span>
          <input type="range" id="acSat" class="srange" min="8" max="100" step="1" value="${Math.round(customAccent.s * 100)}" />
          <i class="accent-custom__dot" id="acDot" style="background:hsl(${customAccent.h} ${Math.round(customAccent.s * 100)}% 58%)"></i>
        </div>
        <div class="accent-custom__picks">
          ${[[8, .72, '朱红'], [28, .80, '橙'], [45, .78, '琥珀'], [95, .55, '草绿'], [155, .60, '青绿'], [190, .68, '湖蓝'], [215, .72, '海蓝'], [248, .62, '靛'], [272, .58, '紫'], [305, .55, '品红'], [332, .62, '玫红'], [0, 0, '纯灰']]
            .map(([h, s, name]) => `<button class="accent-sw" title="${name}" data-act="accent-pick:${h}:${s}" style="background:hsl(${h} ${Math.round(s * 100)}% 58%)"></button>`).join('')}
        </div>
      </div>

      <div class="ssub">主题色卡</div>
      <p class="snote">${window.DMTheme ? window.DMTheme.list.length : 0} 套主题 = 一套中性底色 + 一支主题强调色 + 明暗。上面两条轨选「跟随主题」时读的就是它们的色。</p>
      <div class="theme-grid-wrap">${window.DMTheme ? window.DMTheme.render() : ''}</div>
      <p class="snote">${window.DMTheme ? window.DMTheme.list.length : 0} 套主题只管颜色。材质 token（面板、描边、阴影、模糊、遮罩）保持中性灰。封面太黑或太灰时会把饱和度和亮度抬到能用的区间；没封面、或者封面还没读出来时，自动退回主题色。</p>
    </section>

    <div class="ssetblock" data-sg="look">${window.DMVisual ? window.DMVisual.render() : ''}</div>

    <section class="sgroup" data-sg="play">
      <h2>播放</h2>
      <div class="srow"><span>音量</span><input type="range" min="0" max="100" value="${state.volume}" id="setVol" class="srange" /><span class="srow__num tnum" id="setVolNum">${state.volume}%</span></div>
      <div class="srow"><span>播放模式</span>
        <div class="seg seg--wrap">
          ${MODE_NAME.map((n, i) => `<button class="seg__btn ${playMode === i ? 'is-on' : ''}" data-act="mode:${i}" title="${MODE_TIP[i]}">${n}</button>`).join('')}
        </div>
      </div>
      <div class="srow"><span>随机</span>
        <div class="seg"><button class="seg__btn ${playMode === 2 ? 'is-on' : ''}" data-act="mode:${playMode === 2 ? 'seq' : 2}">${playMode === 2 ? '已开启' : '已关闭'}</button></div>
      </div>
      <p class="snote">当前：<b>${MODE_NAME[playMode]}</b> — ${MODE_TIP[playMode]}。随机是一个开关，开着时循环按钮显示的仍是它下面那个顺序态；上一首在随机里按来路退回，不会又随机一首。</p>

      <div class="srow"><span>启动时接着上次放</span>
        <div class="seg">
          <button class="seg__btn ${prefs.resumeOnStart ? 'is-on' : ''}" data-act="pref:resumeOnStart:1">开启</button>
          <button class="seg__btn ${prefs.resumeOnStart ? '' : 'is-on'}" data-act="pref:resumeOnStart:0">关闭</button>
        </div>
      </div>
      <p class="snote">开着时，下次打开会把你上次听的那首摆回播放条、停在原来那秒，<b>但不出声</b>，按播放才继续；关掉就还是从第一首开始。位置每 3 秒记一次，关窗口那一下也会再记一次。</p>
      <div class="srow"><span>续播记录</span>
        <button class="btn btn--ghost" data-act="session-clear">清掉</button>
      </div>
      <p class="snote">清掉以后，这次打开还是现在这首，但下次启动不会再接着它。文件、播放列表一概不动。</p>
    </section>

    <section class="sgroup" data-sg="play">
      <h2>播放栏</h2>
      ${window.DMExp ? DMExp.rows('player') : ''}
    </section>

    <section class="sgroup" data-sg="system">
      <h2>系统</h2>
      <p class="snote">这三个开关只作用于当前这台电脑上的这一份程序，跟皮肤、歌单那些不一样，不会跟着账号走。</p>

      <div class="srow"><span>开机自启动</span>
        <div class="seg">
          <button class="seg__btn ${prefs.autoStart ? 'is-on' : ''}" data-act="pref:autoStart:1">开启</button>
          <button class="seg__btn ${prefs.autoStart ? '' : 'is-on'}" data-act="pref:autoStart:0">关闭</button>
        </div>
      </div>
      <p class="snote">写进当前用户的启动项（注册表 Run 键），不需要管理员权限；关掉就是把它删掉，不留后台服务。</p>

      <div class="srow"><span>关闭主窗口时</span>
        <div class="seg">
          <button class="seg__btn ${prefs.closeToTray ? 'is-on' : ''}" data-act="pref:closeToTray:1">托盘</button>
          <button class="seg__btn ${prefs.closeToTray ? '' : 'is-on'}" data-act="pref:closeToTray:0">退出</button>
        </div>
      </div>
      <p class="snote">只管右上角的关闭（×）。选「托盘」时窗口藏起来、音乐不停，左键托盘图标唤回；选「退出」就是真的退出。最小化（—）跟这个无关，永远是缩到任务栏、进程继续跑。默认收进托盘。</p>

      <div class="srow"><span>播放时阻止睡眠</span>
        <div class="seg">
          <button class="seg__btn ${prefs.preventSleep ? 'is-on' : ''}" data-act="pref:preventSleep:1">开启</button>
          <button class="seg__btn ${prefs.preventSleep ? '' : 'is-on'}" data-act="pref:preventSleep:0">关闭</button>
        </div>
      </div>
      <p class="snote">只在「正在播放」时按住系统的睡眠计时，暂停或播完就放开；不拦关屏，屏幕该黑还是会黑。默认开启。</p>
    </section>

    <section class="sgroup" data-sg="system">
      <h2>快捷键</h2>
      <p class="snote">全局生效，程序收在托盘里也能用。</p>
      <div class="srow"><span>播放 / 暂停</span><span class="skeys"><kbd class="skey">Ctrl</kbd><kbd class="skey">Alt</kbd><kbd class="skey">Space</kbd></span></div>
      <div class="srow"><span>上一首 / 下一首</span><span class="skeys"><kbd class="skey">Ctrl</kbd><kbd class="skey">Alt</kbd><kbd class="skey">←</kbd><kbd class="skey">→</kbd></span></div>
      <div class="srow"><span>桌面歌词</span><span class="skeys"><kbd class="skey">Ctrl</kbd><kbd class="skey">Alt</kbd><kbd class="skey">L</kbd></span></div>
      <div class="srow"><span>收起 / 唤回</span><span class="sdimb">关闭窗口收进托盘，左键托盘图标唤回</span></div>
    </section>

    <section class="sgroup" data-sg="library">
      <h2>曲库</h2>
      <div class="srow"><span>已收录</span><b class="tnum">${lib().length} 首</b></div>
      <div class="srow"><span>添加音乐</span>
        <div class="seg">
          <button class="seg__btn" data-act="scan">扫描文件夹</button>
          <button class="seg__btn" data-act="open-files">打开文件</button>
        </div>
      </div>
      ${window.DMExp ? `<div class="ssub">导入与扫描</div>${DMExp.rows('library')}` : ''}
    </section>

    <section class="sgroup" data-sg="ui">
      <h2>首页问候</h2>
      <p class="snote">“<span id="greetWordNote">${greetingWordFor(new Date().getHours())}</span>”后面那两个字随便填，最多 30 个字。字越多字号越小，实在长了会折成两行，不会撑破版心；清空就回到「亲爱的」。改完立刻生效，不用重启。</p>
      <div class="srow"><span>你的称呼</span>
        <input class="sinput sinput--nick" id="setNick" type="text" maxlength="30" value="${safe(helloName)}" placeholder="亲爱的" spellcheck="false" autocomplete="off" />
      </div>
      <div class="srow"><span>现在的样子</span><b id="nickPreview">${safe(greetingWordFor(new Date().getHours()))} ${safe(helloName)}</b></div>
      <div class="srow"><span>改乱了</span>
        <button class="btn btn--ghost" data-act="nick-reset">用「亲爱的」</button>
      </div>
    </section>

    <section class="sgroup" data-sg="system">
      <h2>数据与备份</h2>
      <p class="snote">重装以后默认设置当然全回到出厂值。这里可以把现在这一套装进一个预设文件带走，导回来就是原样：主题、外观、字体字号、歌词、播放栏开关、侧栏顺序、歌单、喜欢、最近播放、自定义歌词源、问候称呼——全都在这一个文件里。</p>
      <div class="srow"><span>预设文件</span>
        <div class="seg">
          <button class="seg__btn" data-act="preset-export">导出预设</button>
          <button class="seg__btn" data-act="preset-import">导入预设</button>
        </div>
      </div>
      <p class="snote"><b>背景图片不在里面。</b>背景是你本机的图片素材，换个机器路径就失效了，所以预设只搬设置、不搬图；重装以后到「外观」里重新挑一次那张图就行。导入会覆盖当前的界面设置，曲库音频文件和你磁盘上的歌一概不动。</p>
      <div class="srow"><span>恢复出厂</span>
        <button class="seg__btn seg__btn--danger" data-act="preset-reset">恢复默认设置</button>
      </div>
      <p class="snote">主题、外观、字体字号、歌词、播放栏开关、侧栏顺序、歌单、喜欢、最近播放、问候称呼全部清空回出厂，<b>背景图也一起清掉</b>。听歌统计和续播记录属于你的账本，不动。</p>
    </section>

    <section class="sgroup" data-sg="system">
      <h2>Windows 集成</h2>
      <p class="snote">让它像系统自带播放器那样长进 Windows：媒体键、音量面板上的媒体卡片、任务栏图标按钮、双击音频文件直接开。</p>
      <div class="srow"><span>系统媒体控制</span><b id="wgMedia">${winState ? (winState.media ? '已接管' : '未接管') : '…'}</b>
        <span class="sdimb">音量面板 / 锁屏 / 蓝牙耳机读的是这一份</span>
      </div>
      <div class="srow"><span>音频文件关联</span><b id="wgAssoc">${winState ? (winState.registered ? '已登记' : '未登记') : '…'}</b>
        <span class="sdimb" id="wgFormats">${winState ? `${winState.exts} / ${winState.total} 种格式挂在「打开方式」里${winState.defaults ? ` · ${winState.defaults} 种已是默认` : ''}` : ''}</span>
      </div>
      <div class="srow"><span>登记与默认</span>
        <div class="seg">
          <button class="seg__btn seg__btn--accent" data-act="win-assoc">设为默认播放器</button>
          <button class="seg__btn" data-act="win-unassoc">取消登记</button>
        </div>
      </div>
      <p class="snote">Win10 起系统不允许程序自己抢默认应用，必须你本人在设置里点一下，所以这个按钮只做两件事：把音频格式登记进「打开方式」，然后把系统「默认应用」直接翻到梦之音乐那一页。<b>翻过去以后还要点「设置默认值」→ 勾上 mp3、flac、wav 这些 → 保存</b>，那一下必须你亲手点，程序替不了。做完回来看「音频文件关联」会变成「N 种已是默认」。</p>
      <div class="srow"><span>默认应用页</span>
        <button class="btn btn--ghost" data-act="win-defaults">打开设置</button>
      </div>
    </section>

    <section class="sgroup" data-sg="about">
      <h2>关于</h2>
      <div class="srow"><span>版本</span><b>${appVersion ? `梦之音乐 v${appVersion}` : '梦之音乐'} · 内核 Tauri 2 + WebView2</b></div>
    </section>

    <section class="sgroup" data-sg="about">
      <h2>运行时与第三方</h2>
      <p class="snote">多数组件是 MIT / Apache-2.0 双许可或 SIL OFL 字体；解码核心 symphonia 是 MPL-2.0（未改源码，源码取自 crates.io）；只有 WebView2 运行时是运行必需：Win11 自带，Win10 可能没有，点右边按钮去微软官网装，本程序不会自动下载或静默安装。完整清单与许可全文见下方「声明」。</p>
      <div class="srow"><span>WebView2 运行时</span>
        <span class="sdimb">微软许可 · 可再分发 · Win11 自带，Win10 可能没有</span>
        <button class="btn" data-act="open-ext" data-url="https://developer.microsoft.com/microsoft-edge/webview2/">官方下载</button>
      </div>
      <div class="srow"><span>Tauri 2</span><span class="sdimb">MIT / Apache-2.0 · 应用宿主（窗口、WebView2 承载、前后端通信）· 已内置</span></div>
      <div class="srow"><span>rodio + symphonia</span><span class="sdimb">MIT / Apache-2.0 + MPL-2.0 · 音频解码（FLAC / MP3 / AAC / Vorbis，不依赖系统解码器）· 已内置</span></div>
      <div class="srow"><span>cpal</span><span class="sdimb">Apache-2.0 · WASAPI 音频输出 · 已内置</span></div>
      <div class="srow"><span>lofty + image</span><span class="sdimb">MIT / Apache-2.0 · 标签与内嵌封面读取、封面缩放 · 已内置</span></div>
      <div class="srow"><span>DM Sans / Playfair Display</span><span class="sdimb">SIL OFL 1.1 · 界面字体 · 已内置</span></div>
    </section>

    <p class="snote snote--center" data-sg="about"><button class="textlink" data-act="open-notices">声明</button></p>
      </div>
    </div>`;
}

/* 设置页分类：左边选一类，右边只显示这一类的分区。
   选中项存 localStorage —— 改任何偏好都会整页重绘设置页，不存的话每次都被打回第一页 */
const SETCAT_KEY = 'dm.settingsCat';
const SETCAT_IDS = ['look', 'lyric', 'play', 'ui', 'system', 'library', 'about'];
let settingsCat = (() => {
  try {
    const v = localStorage.getItem(SETCAT_KEY);
    return SETCAT_IDS.includes(v) ? v : 'look';
  } catch { return 'look'; }
})();

function applySettingsCat() {
  const nav = $('#setNav');
  const pane = $('#setPane');
  if (!nav || !pane) return;
  nav.querySelectorAll('[data-sgbtn]').forEach((b) => {
    const on = b.dataset.sgbtn === settingsCat;
    b.classList.toggle('is-on', on);
    b.setAttribute('aria-selected', on ? 'true' : 'false');
  });
  pane.querySelectorAll('[data-sg]').forEach((el) => { el.hidden = el.dataset.sg !== settingsCat; });
}

function bindSettingsNav() {
  const nav = $('#setNav');
  if (!nav) return;
  nav.addEventListener('click', (e) => {
    const b = e.target.closest('[data-sgbtn]');
    if (!b || b.dataset.sgbtn === settingsCat) return;
    settingsCat = b.dataset.sgbtn;
    try { localStorage.setItem(SETCAT_KEY, settingsCat); } catch {}
    applySettingsCat();
    const page = $('#pageOther');
    if (page) page.scrollTop = 0;
  });
}

/* 界面尺寸的两个滑杆：拖的时候只改 CSS 变量，不重建面板（不然滑块会被重建回去） */
function bindUiSize() {
  const rw = document.getElementById('uiRailW');
  const wm = document.getElementById('uiWMax');
  if (rw) rw.addEventListener('input', () => {
    const v = Math.min(160, Math.max(56, Number(rw.value) || 66));
    try { localStorage.setItem(UI_RAILW_KEY, String(v)); } catch {}
    applyUiSize();
    const n = document.getElementById('uiRailWNum');
    if (n) n.textContent = v + 'px';
  });
  if (wm) wm.addEventListener('input', () => {
    const v = Math.min(1400, Math.max(640, Number(wm.value) || UI_WMAX_DEF));
    try { localStorage.setItem(UI_WMAX_KEY, String(v)); } catch {}
    applyUiSize();
    const n = document.getElementById('uiWMaxNum');
    if (n) n.textContent = v + 'px';
  });
  const ph = document.getElementById('uiPh');
  if (ph) ph.addEventListener('input', () => {
    const v = Math.min(140, Math.max(64, Number(ph.value) || UI_PH_DEF));
    try { localStorage.setItem(UI_PH_KEY, String(v)); } catch {}
    applyUiSize();
    const n = document.getElementById('uiPhNum');
    if (n) n.textContent = v + 'px';
  });
}

/* 设置页里的「你的称呼」输入框：改一个字，首页立刻跟着变 */
function bindHomeSettings() {
  const inp = $('#setNick');
  if (!inp) return;
  inp.addEventListener('input', () => {
    const clipped = clipHello(inp.value);
    helloName = clipped || HELLO_DEFAULT;
    try { localStorage.setItem(HELLO_KEY, helloName); } catch {}
    applyHelloName();
    const pv = $('#nickPreview');
    if (pv) pv.textContent = `${greetingWordFor(new Date().getHours())} ${helloName}`;
  });
}

/* ---- 搜索 ---- */
function viewSearch(q) {
  const kw = q.trim().toLowerCase();
  const hits = lib().filter((t) =>
    [t.title, t.artist, t.album].filter(Boolean).join(' ').toLowerCase().includes(kw));
  return `
    <header class="vhead">
      <div><h1>搜索「${safe(q)}」</h1><p class="vhead__meta">${hits.length} 个结果</p></div>
      ${hits.length ? '<div class="vhead__actions"><button class="btn btn--primary" data-act="play-search">播放结果</button></div>' : ''}
    </header>
    ${hits.length ? trackList(hits, { key: 'search' }) : '<p class="empty">没有匹配的曲目。</p>'}`;
}

/* ---- 渲染入口 ---- */
function renderView(view) {
  const root = $('#viewRoot');
  const [base, arg] = view.split(':');
  let html = '';
  if (base === 'library') html = viewLibrary();
  else if (base === 'artists') html = viewArtists();
  else if (base === 'artist') html = viewArtist(arg);
  else if (base === 'playlists') html = viewPlaylists();
  else if (base === 'playlist') html = viewPlaylist(Number(arg));
  else if (base === 'liked') html = viewLiked();
  else if (base === 'recent') html = viewRecent();
  else if (base === 'smart') html = viewSmart(Number(arg));
  else if (base === 'smartedit') html = viewSmartEdit();
  else if (base === 'radio') html = viewRadio();
  else if (base === 'podcast') html = viewPodcast();
  else if (base === 'settings') html = viewSettings();
  else if (base === 'stats') html = viewStats();
  else if (base === 'search') html = viewSearch(arg || '');
  else html = `<header class="vhead"><div><h1>${VIEW_TITLE[base] || base}</h1></div></header>`;
  root.innerHTML = html;
  paintListCovers(root);
  if (base === 'smartedit') updateSmartPreview();
  if (base === 'settings') bindRailEditor();
  if (base === 'settings' && window.DMLyricSource) window.DMLyricSource.bind();
  if (base === 'settings') bindHomeSettings();
  if (base === 'settings') bindUiSize();
  if (base === 'settings') { bindSettingsNav(); applySettingsCat(); }
  /* 进设置页顺便问一次 Windows 集成现状，别拿旧数据糊人 */
  if (base === 'settings') send('win-state');
}

/* ---- 视图内交互 ---- */
/* 配色里的自定义强调色：色相/饱和两个滑杆实时改，松手也不会重画面板，
   免得拖动过程中面板被重建、滑杆跳回原位 */
document.addEventListener('input', (e) => {
  const t = e.target;
  if (!t || (t.id !== 'acHue' && t.id !== 'acSat')) return;
  const hue = document.getElementById('acHue');
  const sat = document.getElementById('acSat');
  if (!hue || !sat) return;
  setCustomAccent(Number(hue.value), Number(sat.value) / 100);
});

$('#viewRoot').addEventListener('click', (e) => {
  /* 音乐库表头：点一下排序，再点一下反向 */
  const th = e.target.closest('[data-sort]');
  if (th) {
    const k = th.dataset.sort;
    /* 升序 → 降序 → 取消，点第三下回到曲库原顺序 */
    if (libSort.key === k) {
      if (libSort.dir === 1) libSort.dir = -1;
      else { libSort.key = ''; libSort.dir = 1; }
    } else { libSort.key = k; libSort.dir = 1; }
    saveLibSort();
    return paintView('library');
  }
  /* 智能列表的删除要排在卡片点击之前，不然删完又跳进去 */
  const sdel = e.target.closest('[data-smart-del]');
  if (sdel) {
    e.stopPropagation();
    const defs = loadSmart();
    defs.splice(Number(sdel.dataset.smartDel), 1);
    saveSmart(defs);
    return paintView(currentView);
  }
  const sruleDel = e.target.closest('[data-smart-delrule]');
  if (sruleDel && smartDraft) {
    smartDraft.rules.splice(Number(sruleDel.dataset.smartDelrule), 1);
    if (!smartDraft.rules.length) smartDraft.rules.push({ field: 'artist', op: 'contains', value: '' });
    return renderView('smartedit');
  }
  const sEdit = e.target.closest('[data-smart-edit]');
  if (sEdit) {
    const def = loadSmart()[Number(sEdit.dataset.smartEdit)];
    if (def) {
      smartDraft = JSON.parse(JSON.stringify(def));
      goView('smartedit');
    }
    return;
  }
  const sCard = e.target.closest('[data-smart-card]');
  if (sCard) return goView(`smart:${sCard.dataset.smartCard}`);

  const del = e.target.closest('[data-del]');
  if (del) {
    e.stopPropagation();
    const pls = loadPl();
    pls.splice(Number(del.dataset.del), 1);
    savePl(pls);
    paintView(currentView);
    return;
  }
  const rowLike = e.target.closest('[data-like]');
  if (rowLike) {
    e.stopPropagation();
    return toggleRowLike(Number(rowLike.dataset.like), rowLike);
  }
  const rowAdd = e.target.closest('[data-addpl]');
  if (rowAdd) {
    e.stopPropagation();
    return openPlMenu(Number(rowAdd.dataset.addpl), rowAdd);
  }
  const rowQueue = e.target.closest('[data-toqueue]');
  if (rowQueue) {
    e.stopPropagation();
    send('queue-insert', { index: Number(rowQueue.dataset.toqueue) });
    return;
  }
  const row = e.target.closest('.lrow');
  if (row) {
    const more = e.target.closest('[data-detail]');
    if (more) { e.stopPropagation(); return openDetail(Number(more.dataset.detail)); }
    const list = row.closest('.llist');
    const key = list?.dataset.list;
    const i = Number(row.dataset.i);
    let items = [];
    if (key === 'lib') items = libSorted();
    else if (key === 'liked') items = likedTracks();
    else if (key === 'recent') items = recentTracks();
    else if (key === 'smart') {
      const def = loadSmart()[Number(list.dataset.si)];
      items = def ? smartTracks(def) : [];
    }
    else if (key === 'artist') items = lib().filter((t) => artistOf(t) === currentView.split(':')[1]);
    else if (key === 'search') {
      const q = currentSearch.toLowerCase();
      items = lib().filter((t) => [t.title, t.artist, t.album].filter(Boolean).join(' ').toLowerCase().includes(q));
    } else if (key === 'pod') items = lib().filter((t) => (t.durationMs || 0) >= 15 * 60 * 1000);
    else if (key === 'pl') {
      const pl = loadPl()[Number(currentView.split(':')[1])];
      items = pl ? pl.keys.map((k) => lib().find((t) => `${t.title}||${t.artist || ''}` === k)).filter(Boolean) : [];
    }
    const target = items[i];
    const abs = lib().indexOf(target);
    if (abs >= 0) playIndices([abs, ...items.slice(i + 1).map((t) => lib().indexOf(t))]);
    return;
  }

  const acard = e.target.closest('[data-artist]');
  if (acard) return goView(`artist:${acard.dataset.artist}`);

  const smart = e.target.closest('[data-smart]');
  if (smart) return goView(smart.dataset.smart);

  const pcard = e.target.closest('[data-pl]');
  if (pcard && !e.target.closest('[data-del]')) return goView(`playlist:${pcard.dataset.pl}`);

  const ra = e.target.closest('[data-radio-album]');
  if (ra) {
    const a = ra.dataset.radioAlbum;
    return playIndices(lib().map((t, i) => (t.album === a ? i : -1)).filter((i) => i >= 0));
  }
  const rr = e.target.closest('[data-radio-artist]');
  if (rr) {
    const a = rr.dataset.radioArtist;
    return playIndices(lib().map((t, i) => (artistOf(t) === a ? i : -1)).filter((i) => i >= 0));
  }

  const act = e.target.closest('[data-act]');
  if (!act) return;
  const a = act.dataset.act;
  if (a.startsWith('nav:')) return goView(a.slice(4));
  if (a === 'play-lib') return playIndices(libSorted().map((t) => lib().indexOf(t)));
  if (a === 'lib-sort') {
    openSortMenu(act, libSort, (key, dir) => {
      libSort = { key, dir };
      saveLibSort();
      const page = $('#pageOther');
      const keep = page ? page.scrollTop : 0;
      renderView('library');
      if (page) page.scrollTop = keep;
    }, { allowDefault: true, title: '音乐库排序' });
    return;
  }
  if (a === 'smart-new') {
    smartDraft = {
      id: '', name: '新智能列表', match: 'all',
      rules: [{ field: 'artist', op: 'contains', value: '' }],
      sort: 'title', dir: 'asc',
    };
    return goView('smartedit');
  }
  if (a === 'smart-addrule') {
    if (!smartDraft) return;
    smartDraft.rules.push({ field: 'artist', op: 'contains', value: '' });
    renderView('smartedit');
    return;
  }
  if (a.startsWith('smart-match:')) {
    if (!smartDraft) return;
    smartDraft.match = a.split(':')[1] === 'any' ? 'any' : 'all';
    renderView('smartedit');
    return;
  }
  if (a.startsWith('smart-sort:')) {
    if (!smartDraft) return;
    smartDraft.sort = a.slice(11);
    renderView('smartedit');
    return;
  }
  if (a.startsWith('smart-dir:')) {
    if (!smartDraft) return;
    smartDraft.dir = a.slice(10) === 'desc' ? 'desc' : 'asc';
    renderView('smartedit');
    return;
  }
  if (a === 'smart-save') {
    if (!smartDraft) return goView('playlists');
    const rules = (smartDraft.rules || []).filter((r) => r && r.field && (
      r.field === 'liked' || r.field === 'lossless' || String(r.value || '').trim() !== ''));
    const def = {
      id: smartDraft.id || `sl${Date.now().toString(36)}`,
      name: (smartDraft.name || '').trim() || '未命名智能列表',
      match: smartDraft.match === 'any' ? 'any' : 'all',
      rules,
      sort: smartDraft.sort || '',
      dir: smartDraft.dir === 'desc' ? 'desc' : 'asc',
    };
    const defs = loadSmart();
    const at = defs.findIndex((x) => x.id === def.id);
    if (at >= 0) defs[at] = def; else defs.push(def);
    saveSmart(defs);
    smartDraft = null;
    return goView('playlists');
  }
  if (a === 'play-smart') {
    const def = loadSmart()[Number(act.dataset.i)];
    if (!def) return;
    return playIndices(smartTracks(def).map((t) => lib().indexOf(t)).filter((x) => x >= 0));
  }
  if (a === 'play-liked') {
    const keys = liked;
    return playIndices(lib().map((t, i) => (keys.has(`${t.title}||${t.artist || ''}`) ? i : -1)).filter((i) => i >= 0));
  }
  if (a === 'recent-clear') {
    recentList = [];
    try { localStorage.setItem(RECENT_KEY, '[]'); } catch {}
    return paintView('recent');
  }
  if (a === 'shuffle-lib') {
    const idx = lib().map((_, i) => i).sort(() => Math.random() - 0.5);
    return playIndices(idx);
  }
  if (a === 'scan') return send('open-folder');
  if (a === 'open-files') return send('open-files');
  if (a === 'play-artist') {
    const name = act.dataset.name;
    return playIndices(lib().map((t, i) => (artistOf(t) === name ? i : -1)).filter((i) => i >= 0));
  }
  if (a === 'radio-all') {
    const idx = lib().map((_, i) => i).sort(() => Math.random() - 0.5).slice(0, 40);
    return playIndices(idx);
  }
  if (a === 'play-search') {
    const q = currentSearch.toLowerCase();
    return playIndices(lib().map((t, i) =>
      ([t.title, t.artist, t.album].filter(Boolean).join(' ').toLowerCase().includes(q) ? i : -1)).filter((i) => i >= 0));
  }
  if (a === 'play-pl') {
    const pl = loadPl()[Number(act.dataset.pl)];
    if (!pl) return;
    return playIndices(pl.keys.map((k) => lib().findIndex((t) => `${t.title}||${t.artist || ''}` === k)).filter((i) => i >= 0));
  }
  if (a === 'pl-new') {
    const name = window.prompt('新播放列表名字', `新列表 ${loadPl().length + 1}`);
    if (!name) return;
    const pls = loadPl();
    pls.push({ name, keys: [] });
    savePl(pls);
    return paintView('playlists');
  }
  if (a === 'pl-from-queue') {
    const keys = state.items.map((t) => `${t.title}||${t.artist || ''}`);
    if (!keys.length) return;
    const pls = loadPl();
    pls.push({ name: `队列 ${new Date().getMonth() + 1}/${new Date().getDate()}`, keys });
    savePl(pls);
    return paintView('playlists');
  }
  /* 设置页里的重画一律走 DMRepaintSettings：它会把 #pageOther 的滚动位置原样放回。
   直接 paintView('settings') 会强制 scrollTop = 0，点一下色卡就跳回顶部。 */
  if (a === 'theme:light') { setLight(true); return window.DMRepaintSettings(); }
  if (a === 'theme:dark') { setLight(false); return window.DMRepaintSettings(); }
  if (a.startsWith('theme-set:')) {
    /* 主题色卡是经典的子集：在液态玻璃下点色卡先归位到经典 */
    if (window.DMStyle && typeof window.DMStyle.claimClassic === 'function') window.DMStyle.claimClassic();
    /* 点主题卡 = 明确要这套主题的明暗，手动覆盖当场作废；
       但背景还是预设色板的话，明暗仍归色板，不会跟着主题乱翻。 */
    try { if (window.DMVisual && DMVisual.clearLightOverride) DMVisual.clearLightOverride(); } catch {}
    /* 色卡同时挂在「强调色来源」和「背景配色来源」两个父级下面：
       已经有父级认领它（按钮跟着主题，或者背景跟着主题）就不动，
       一个父级都没认领，才让当前这一栏的父级跳到「跟随主题」。 */
    var bgHoldsTheme = false;
    try { bgHoldsTheme = !!(window.DMVisual && DMVisual.state && DMVisual.state.src === 'theme'); } catch {}
    if (accentFrom !== 'theme' && !bgHoldsTheme) setAccentFrom('theme');
    var tid = a.slice(10);
    if (window.DMTheme) window.DMTheme.apply(tid, true);
    /* 卡上那颗太阳/月亮说的是这张卡的明暗。背景还挂在预设色板上时，
       预设会把明暗拽回自己那一档，结果卡是浅色、整页却是深色，看着就像没点上。
       这里把明暗拉回卡自己的档，两边不再各说各话。 */
    try {
      var tt = (window.DMTheme && DMTheme.list || []).filter(function (x) { return x.id === tid; })[0];
      var wantLight = !!(tt && tt.mode === 'light');
      if (document.body.classList.contains('light') !== wantLight && window.DMVisual && DMVisual.setLightOverride) {
        DMVisual.setLightOverride(wantLight);
        if (window.DMTheme) window.DMTheme.apply(tid, true);
      }
    } catch {}
    return window.DMRepaintSettings();
  }
  if (a === 'ui-size-reset') {
    try { localStorage.removeItem(UI_RAILW_KEY); localStorage.removeItem(UI_WMAX_KEY); localStorage.removeItem(UI_PH_KEY); } catch {}
    applyUiSize();
    return window.DMRepaintSettings();
  }
  if (a === 'rail:show') { setRail(false); return window.DMRepaintSettings(); }
  if (a === 'rail:hide') { setRail(true); return window.DMRepaintSettings(); }
  if (a === 'nick-reset') {
    setHelloName(HELLO_DEFAULT);
    const page = $('#pageOther');
    const keep = page ? page.scrollTop : 0;
    renderView('settings');
    if (page) page.scrollTop = keep;
    return;
  }
  if (a.startsWith('lyric-align:')) {
    setLyricAlign(a.slice(12));
    const page = $('#pageOther');
    const keep = page ? page.scrollTop : 0;
    renderView('settings');
    if (page) page.scrollTop = keep;
    return;
  }
  if (a.startsWith('accent-from:')) {
    setAccentFrom(a.slice(12));
    const page = $('#pageOther');
    const keep = page ? page.scrollTop : 0;
    renderView('settings');
    if (page) page.scrollTop = keep;
    return;
  }
  if (a.startsWith('accent-pick:')) {
    const parts = a.slice(12).split(':');
    setCustomAccent(parseFloat(parts[0]), parseFloat(parts[1]));
    const page = $('#pageOther');
    const keep = page ? page.scrollTop : 0;
    renderView('settings');
    if (page) page.scrollTop = keep;
    return;
  }
  if (a.startsWith('exp:')) {
    const parts = a.split(':');
    const key = parts[1];
    const val = parts.slice(2).join(':');
    if (window.DMExp) {
      if (key === 'ctl') DMExp.set('ctl', val);
      else if (key === 'center' || key === 'karaoke' || key === 'longnote' ||
               key === 'ignoreArt' || key === 'scanOnStart' || key === 'rainbow') DMExp.set(key, null);
      else DMExp.set(key, val);
    }
    const page = $('#pageOther');
    const keep = page ? page.scrollTop : 0;
    renderView('settings');
    if (page) page.scrollTop = keep;
    /* 「忽略冠词」改完，当前列表页的排序也跟着变 */
    if (key === 'ignoreArt' && currentView && currentView !== 'settings') renderView(currentView);
    return;
  }
  if (a === 'rescan') { send('rescan'); return modeToast('正在重新扫描音乐库…'); }
  if (a === 'win-assoc') { send('win-assoc', { action: 'register' }); return modeToast('已打开默认应用页：点「设置默认值」→ 勾选音频格式 → 保存'); }
  if (a === 'win-unassoc') { send('win-assoc', { action: 'remove' }); return; }
  if (a === 'win-defaults') { send('win-open-defaults'); return; }
  if (a === 'open-notices') { send('open-notices'); return; }
  if (a === 'dupes') { send('dupes'); return modeToast('正在比对重复文件…'); }
  if (a === 'go-stats') { return goView('stats'); }
  if (a === 'preset-export') {
    /* 把所有 dm.* 交给宿主写盘。背景图（dm.clear.wall）不交，
       它存的是本机素材，搬走也用不了，宿主导出时也会再剔一遍 */
    const ls = {};
    try {
      for (let i = 0; i < localStorage.length; i++) {
        const k = localStorage.key(i);
        if (!k || !k.startsWith('dm.') || k === 'dm.clear.wall') continue;
        ls[k] = localStorage.getItem(k) ?? '';
      }
    } catch (e) { return modeToast('读不到本机设置：' + e.message); }
    send('export-preset', { ls });
    return;
  }
  if (a === 'preset-import') { send('import-preset'); return; }
  if (a === 'preset-reset') {
    /* 清设置是不可逆的，两下确认：第一下把按钮变成「确认」，5 秒内不点就自己退回去 */
    if (act.dataset.armed !== '1') {
      act.dataset.armed = '1';
      act.classList.add('is-armed');
      act.innerHTML = '再点一次，确认清空';
      clearTimeout(resetArmTimer);
      resetArmTimer = setTimeout(() => {
        act.dataset.armed = '';
        act.classList.remove('is-armed');
        act.innerHTML = '恢复默认设置';
      }, 5000);
      return modeToast('再点一次才会清空设置；背景图也会一起清掉');
    }
    clearTimeout(resetArmTimer);
    try {
      const keys = [];
      for (let i = 0; i < localStorage.length; i++) {
        const k = localStorage.key(i);
        if (k && k.startsWith('dm.')) keys.push(k);
      }
      keys.forEach((k) => localStorage.removeItem(k));
    } catch (e) { return modeToast('清不掉：' + e.message); }
    modeToast('已恢复默认设置');
    setTimeout(() => location.reload(), 700);
    return;
  }
  if (a === 'session-clear') {
    send('session-clear');
    return;
  }
  if (a === 'reveal-at') {
    const p = act.dataset.path;
    if (p) send('reveal-path', { path: p });
    return;
  }
  if (a.startsWith('pref:')) {
    const parts = a.split(':');
    const key = parts[1];
    const val = parts[2] === '1';
    if (!(key in prefs) || prefs[key] === val) return;
    /* 先按点击的值切过去，宿主回推后以回推为准（比如注册表写失败会翻回来） */
    prefs[key] = val;
    const page = $('#pageOther');
    const keep = page ? page.scrollTop : 0;
    renderView('settings');
    if (page) page.scrollTop = keep;
    send('prefs', { patch: { [key]: val } });
    return;
  }
  if (a.startsWith('rail-eye:')) {
    const id = a.slice(9);
    const cfg = loadRailCfg();
    cfg.hidden = cfg.hidden.includes(id) ? cfg.hidden.filter((x) => x !== id) : cfg.hidden.concat([id]);
    saveRailCfg(cfg);
    renderRail();
    // 只改这一行和它的眼睛图标，不整页重绘：
    // 整页重绘会把滚动位置、正在进行的拖拽、鼠标下的按钮一起冲掉，点击就"没反应"了
    const row = document.querySelector(`#railEdit [data-rid="${id}"]`);
    if (row) {
      const off = cfg.hidden.includes(id);
      row.classList.toggle('is-off', off);
      const eye = row.querySelector('.railedit__eye');
      if (eye) {
        eye.innerHTML = off ? EYE_OFF_SVG : EYE_ON_SVG;
        eye.title = off ? '在侧栏显示' : '从侧栏隐藏';
      }
    }
    return;
  }
  if (a === 'rail-reset') {
    try { localStorage.removeItem(RAIL_KEY); } catch {}
    renderRail();
    const page = $('#pageOther');
    const keep = page ? page.scrollTop : 0;
    renderView('settings');
    if (page) page.scrollTop = keep;
    return;
  }
  if (a === 'dp-play') { playIndices([dpIndex]); return closeDetail(); }
  if (a === 'dp-reveal') {
    const t = lib()[dpIndex];
    if (t && t.path) send('reveal-path', { path: t.path });
    return;
  }
  if (a === 'dp-lyric') return send('desktop-lyric');
  if (a === 'dp-current') {
    setInfoPop(false);
    const i = detailIndexOfCurrent();
    if (i >= 0) openDetail(i);
    return;
  }
  if (a.startsWith('mode:')) {
    const v = a.slice(5);
    applyMode(v === 'seq' ? 0 : Number(v));
    return;
  }
});

$('#viewRoot').addEventListener('input', (e) => {
  if (e.target.id === 'setVol') {
      const n = document.getElementById('setVolNum');
      if (n) n.textContent = Math.round(Number(e.target.value)) + '%';
      return setVolume(Number(e.target.value));
    }
  const f = e.target.dataset.f;
  if (!f || !smartDraft) return;
  if (f === 'name') smartDraft.name = e.target.value;
  else if (f === 'value') {
    const ri = Number(e.target.dataset.ri);
    if (smartDraft.rules[ri]) smartDraft.rules[ri].value = e.target.value;
  }
  updateSmartPreview();
});

/* 下拉框换值：字段变了操作符列表也得跟着换，所以直接重画表单 */
$('#viewRoot').addEventListener('change', (e) => {
  const f = e.target.dataset.f;
  if (!f || !smartDraft) return;
  const ri = Number(e.target.dataset.ri);
  if (f === 'field' && smartDraft.rules[ri]) {
    smartDraft.rules[ri].field = e.target.value;
    const ops = opListOf(e.target.value);
    smartDraft.rules[ri].op = ops.length ? ops[0][0] : '';
    if (e.target.value === 'liked' || e.target.value === 'lossless') smartDraft.rules[ri].value = '';
    renderView('smartedit');
  } else if (f === 'op' && smartDraft.rules[ri]) {
    smartDraft.rules[ri].op = e.target.value;
    updateSmartPreview();
  }
});

/* ---------------- 首页「为你推荐」 ----------------
   纯本地：喜欢 + 最近播放推出口味，再从曲库挑同艺人、同专辑、高规格、长尾四类。
   同一个种子算出来是同一批，点「换一批」换种子重算。不联网、不改文件。 */
const REC_SEED_KEY = 'dm.rec.seed';
let recSeed = 0;
let recList = [];

try { recSeed = Number(localStorage.getItem(REC_SEED_KEY) || 0) || 0; } catch { recSeed = 0; }

/* mulberry32：小而稳的伪随机，同种子同结果 */
function recRand() {
  recSeed = (recSeed + 0x6D2B79F5) | 0;
  let t = Math.imul(recSeed ^ (recSeed >>> 15), 1 | recSeed);
  t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
  return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
}

function buildRecs(force) {
  const L = lib();
  if (!L.length) { recList = []; return; }
  if (!force && recList.length) return;
  if (!recSeed) recSeed = (Date.now() % 2147483647) | 0;

  const picked = [];
  const used = new Set();
  const take = (t, why) => {
    if (!t) return false;
    const k = t.path || `${t.title}||${t.artist || ''}`;
    if (used.has(k)) return false;
    used.add(k);
    picked.push({ t, i: L.indexOf(t), why });
    return true;
  };

  /* 口味权重：喜欢 3 分；最近播放按新旧 0.6~2.4 分 */
  const w = new Map();
  const bump = (a, v) => { if (a && a !== '未知艺人') w.set(a, (w.get(a) || 0) + v); };
  likedTracks().forEach((t) => bump(artistOf(t), 3));
  recentList.slice(0, 40).forEach((r, k) => {
    const t = L.find((x) => `${x.title}||${x.artist || ''}` === r.key);
    if (t) bump(artistOf(t), Math.max(0.6, 2.4 - k * 0.05));
  });
  const topArtists = [...w.entries()].sort((a, b) => b[1] - a[1]).slice(0, 6).map((x) => x[0]);

  /* 1) 口味：同艺人里挑最近没放过的 */
  const playedKeys = new Set(recentList.map((r) => r.key));
  for (const a of topArtists) {
    if (picked.length >= 4) break;
    const pool = L.filter((t) => artistOf(t) === a && !playedKeys.has(`${t.title}||${t.artist || ''}`));
    if (pool.length) take(pool[Math.floor(recRand() * pool.length)], `你常听 ${a}`);
  }

  /* 2) 顺着最近播过的专辑铺开 */
  for (const r of recentList.slice(0, 6)) {
    if (picked.length >= 7) break;
    const t = L.find((x) => `${x.title}||${x.artist || ''}` === r.key);
    if (!t || !t.album) continue;
    const same = L.filter((x) => x.album === t.album && x !== t);
    if (same.length) take(same[Math.floor(recRand() * same.length)], `《${t.album}》里的另一首`);
  }

  /* 3) 一张高规格（24 bit 及以上）垫底 */
  if (picked.length < 5) {
    const hifi = L.filter((t) => (t.bits || 0) >= 24
      && !used.has(t.path || `${t.title}||${t.artist || ''}`));
    if (hifi.length) take(hifi[Math.floor(recRand() * hifi.length)], '24 bit 母带规格');
  }

  /* 4) 长尾兜底，补到 9 首（1 首进左侧大卡，余下 8 首正好铺满 4×2 网格） */
  let guard = 0;
  while (picked.length < 9 && guard++ < 300) {
    take(L[Math.floor(recRand() * L.length)], '换换口味');
  }

  recList = picked.filter((x) => x.i >= 0).slice(0, 9);
}

/* ============================================================
   首页「为你推荐」—— 直接铺在页面上，不再弹浮层
   ============================================================ */
function renderRecs() {
  const box = $('#homeRecs');
  const body = $('#recBody');
  if (!box || !body) return;
  if (!recList.length) { box.hidden = true; return; }
  box.hidden = false;

  const count = $('#recCount');
  if (count) count.textContent = `· 共 ${recList.length} 首`;

  const hero = recList[0];
  const heroCov = coverCache.get(ckeyBig(hero.i));
  const cells = recList.slice(1).map((x, k) => {
    const cov = coverCache.get(ckeyBig(x.i));
    return `
      <button class="reccell" data-reci="${k + 1}">
        <span class="reccell__art${cov ? '' : ' reccell__art--ph'}" data-reccover="${x.i}"${cov ? ` style="background-image:url('${cov}')"` : ''}></span>
        <b>${safe(x.t.title)}</b>
        <small>${safe(artistOf(x.t))}</small>
      </button>`;
  }).join('');

  body.innerHTML = `
    <div class="recs__hero">
      <button class="recs__cover${heroCov ? '' : ' recs__cover--ph'}" data-rect="play" data-reccover="${hero.i}"${heroCov ? ` style="background-image:url('${heroCov}')"` : ''}>
        <span class="recs__play"><svg viewBox="0 0 24 24"><path d="M8 5.5 18 12 8 18.5z"/></svg></span>
      </button>
      <h4 class="recs__title">${safe(hero.t.title)}</h4>
      <p class="recs__artist">${safe(artistOf(hero.t))}${hero.t.album ? ' · ' + safe(hero.t.album) : ''}</p>
      <p class="recs__why">${safe(hero.why)}</p>
    </div>
    <div class="recs__grid">${cells}</div>`;

  askRecCovers();
}

/* 没缓存的封面主动要一张（网格和左侧大卡共用一份缓存）
   之前那套 asked 集合只增不减，某次请求丢了那张封面就永远补不回来 —— 改成带超时的待办表 */
function needCover(idx, fromLibrary, size) {
  const big = size >= 256;
  const key = big ? ckeyBig(idx) : (fromLibrary ? ckeyL(idx) : ckeyQ(idx));
  if (coverCache.has(key)) return;
  const t = coverPendingAt.get(key);
  if (t && Date.now() - t < 5000) return;
  coverPendingAt.set(key, Date.now());
  if (big) send('get-cover', { index: idx, lib: true, size });
  else if (fromLibrary) send('get-cover', { index: idx, lib: true });
  else send('get-cover', { index: idx });
}

function askRecCovers() {
  // 推荐卡最大能铺到 300px 宽，高 DPI 下 720 已经比原图清，再大只是白传体积
  recList.forEach((x) => needCover(x.i, true, 720));
}

/* 后端回封面时就地贴，不整块重绘，免得 hover 状态和滚动位置乱跳 */
function applyRecCover(index) {
  const src = coverCache.get(ckeyBig(index));
  if (!src) return;
  $$(`[data-reccover="${index}"]`).forEach((n) => {
    n.style.backgroundImage = `url('${src}')`;
    n.classList.remove('recs__cover--ph', 'reccell__art--ph');
  });
}

$('#homeRecs')?.addEventListener('click', (e) => {
  if (e.target.closest('[data-rect="again"]')) {
    recSeed = (Date.now() % 2147483647) | 0;
    try { localStorage.setItem(REC_SEED_KEY, String(recSeed)); } catch {}
    buildRecs(true);
    renderRecs();
    return;
  }
  if (e.target.closest('[data-rect="play"]')) return playIndices(recList.map((x) => x.i));

  const cell = e.target.closest('[data-reci]');
  if (cell) {
    const k = Number(cell.dataset.reci);
    const seq = recList.slice(k).map((x) => x.i);
    return playIndices(seq.length ? seq : recList.map((x) => x.i));
  }
});

/* 侧栏按钮按用户自定义的顺序首绘（设置还没打开过也要正确） */
renderRail();

/* 歌词对齐 / 强调色来源：开机就把用户上次的口味接上 */
applyLyricAlign();
applyCoverAccent();

/* 调试：把 JS 错误显示出来 */
window.addEventListener('error', (e) => {
  let el = document.getElementById('jsErr');
  if (!el) {
    el = document.createElement('div');
    el.id = 'jsErr';
    el.style.cssText = 'position:fixed;left:0;bottom:0;z-index:99999;background:#c22;color:#fff;font:12px/1.5 monospace;padding:6px 10px;max-width:100%;white-space:pre-wrap';
    document.body.appendChild(el);
  }
  el.textContent = (e.message || 'error') + '  @ ' + String(e.filename || '').split('/').pop() + ':' + e.lineno;
});

