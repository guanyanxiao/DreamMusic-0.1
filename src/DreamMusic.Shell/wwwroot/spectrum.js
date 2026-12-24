/* 播放页频谱：32 段真实 FFT 数据（宿主 NAudio 采样链推过来），
   三种画法：柱状 / 细密 / 波浪；条数、高度、配色都能在播放页里直接换。 */
(function () {
  var cv = document.getElementById('npSpec');
  if (!cv) return;
  var ctx = cv.getContext('2d');

  var DATA = 32;
  var target = new Float32Array(DATA);
  var cur = new Float32Array(DATA);
  var bmax = new Float32Array(DATA);
  var peak = new Float32Array(DATA);
  for (var bi = 0; bi < DATA; bi++) bmax[bi] = 0.01;

  var live = false;
  /* 宿主给的是 dB 归一的绝对值，各段之间本来就该有高低差；
     这里只做"整条"的自适应增益（跟着当前这首的响度走），不做逐段归一，
     逐段归一的结果是每根柱子都被顶到顶，看着像假均衡器。 */
  var GMAX = 0.05;
  var raf = 0;
  var dpr = 1, W = 0, H = 0;
  var np = null;
  function npShown() { return !!(np && !np.hidden); }
  function hasEnergy() {
    for (var i = 0; i < DATA; i++) if (cur[i] > 0.002 || peak[i] > 0.01) return true;
    return false;
  }
  function wantsFrame() { return npShown() && (live || hasEnergy()); }

  var cfg = { mode: 'bars', bars: 48, scale: 1, color: 'theme' };
  try {
    var s = localStorage.getItem('dm.spec.mode'); if (s) cfg.mode = s;
    var b = parseInt(localStorage.getItem('dm.spec.bars') || '', 10); if (b >= 32 && b <= 64) cfg.bars = b;
    var k = parseFloat(localStorage.getItem('dm.spec.scale') || ''); if (k >= 0.5 && k <= 1.8) cfg.scale = k;
    var c = localStorage.getItem('dm.spec.color'); if (c) cfg.color = c;
  } catch (e) {}
  function save() {
    try {
      localStorage.setItem('dm.spec.mode', cfg.mode);
      localStorage.setItem('dm.spec.bars', String(cfg.bars));
      localStorage.setItem('dm.spec.scale', String(cfg.scale));
      localStorage.setItem('dm.spec.color', cfg.color);
    } catch (e) {}
  }

  function accent() {
    try {
      var v = getComputedStyle(document.documentElement).getPropertyValue('--theme-accent').trim();
      return v || '#ff5c8a';
    } catch (e) { return '#ff5c8a'; }
  }
  function parse(h) {
    h = String(h || '').trim();
    var m = /^#([0-9a-f]{6})$/i.exec(h);
    if (m) { var n = parseInt(m[1], 16); return [(n >> 16) & 255, (n >> 8) & 255, n & 255]; }
    m = /^rgba?\(([^)]+)\)$/i.exec(h);
    if (m) { var p = m[1].split(',').map(function (x) { return parseFloat(x); }); return [p[0] | 0, p[1] | 0, p[2] | 0]; }
    return null;
  }
  function mix(a, bb, t) {
    var x = parse(a), y = parse(bb);
    if (!x || !y) return a;
    return 'rgb(' + Math.round(x[0] + (y[0] - x[0]) * t) + ',' +
      Math.round(x[1] + (y[1] - x[1]) * t) + ',' +
      Math.round(x[2] + (y[2] - x[2]) * t) + ')';
  }
  function colorAt(i, n, acc) {
    var k = n <= 1 ? 0 : i / (n - 1);
    if (cfg.color === 'accent') return acc;
    if (cfg.color === 'rainbow') return 'hsl(' + Math.round(300 * k) + ', 88%, 62%)';
    return k < 0.5
      ? mix(acc, '#8f6bff', k * 0.9)
      : mix('#8f6bff', '#5ea6ff', (k - 0.5) * 1.2);
  }

  function resize() {
    if (!npShown()) return;
    var r = cv.getBoundingClientRect();
    dpr = Math.min(2, window.devicePixelRatio || 1);
    W = Math.max(1, Math.round(r.width));
    H = Math.max(1, Math.round(r.height));
    var bw = Math.round(W * dpr), bh = Math.round(H * dpr);
    if (cv.width !== bw || cv.height !== bh) {
      cv.width = bw;
      cv.height = bh;
    }
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  }

  function roundRect(x, y, w, h, r) {
    r = Math.min(r, w / 2, h / 2);
    ctx.beginPath();
    ctx.moveTo(x + r, y);
    ctx.lineTo(x + w - r, y);
    ctx.quadraticCurveTo(x + w, y, x + w, y + r);
    ctx.lineTo(x + w, y + h - r);
    ctx.quadraticCurveTo(x + w, y + h, x + w - r, y + h);
    ctx.lineTo(x + r, y + h);
    ctx.quadraticCurveTo(x, y + h, x, y + h - r);
    ctx.lineTo(x, y + r);
    ctx.quadraticCurveTo(x, y, x + r, y);
    ctx.closePath();
  }

  /* 32 段插值成 n 段：条数调高时是平滑过渡，不是硬抽样 */
  function sampleAt(n, i) {
    var x = (i / (n - 1 || 1)) * (DATA - 1);
    var a = Math.floor(x), f = x - a, b2 = Math.min(DATA - 1, a + 1);
    return cur[a] * (1 - f) + cur[b2] * f;
  }

  function ampOf(i, n) {
    var v = sampleAt(n, i) / (GMAX * 1.02) * cfg.scale;
    return Math.pow(Math.min(1, Math.max(0, v)), 0.82);
  }

  function drawBars(n, acc, thin) {
    var gap = thin ? 2 : 3;
    var slot = (W - gap * (n - 1)) / n;
    var bw = Math.max(1.6, slot * (thin ? 0.42 : 0.55));
    var mid = H / 2;

    for (var i = 0; i < n; i++) {
      var amp = ampOf(i, n);
      var hgt = Math.max(2, amp * (H - 4));
      var x = i * (slot + gap) + (slot - bw) / 2;
      ctx.fillStyle = colorAt(i, n, acc);
      roundRect(x, mid - hgt / 2, bw, hgt, bw / 2);
      ctx.fill();

      if (!thin && peak[i] > 0.06) {
        var ph = Math.max(1.5, Math.min(1, peak[i]) * (H - 4) + 3);
        ctx.globalAlpha = 0.45;
        ctx.fillStyle = '#fff';
        roundRect(x, mid - ph / 2, bw, 1.6, 1);
        ctx.fill();
        roundRect(x, mid + ph / 2 - 1.6, bw, 1.6, 1);
        ctx.fill();
        ctx.globalAlpha = 1;
      }
    }
  }

  function drawWave(n, acc) {
    var mid = H / 2, maxH = (H - 6) / 2;
    var pts = [];
    for (var i = 0; i < n; i++) {
      pts.push({ x: (i / (n - 1)) * W, y: Math.max(1, ampOf(i, n) * maxH) });
    }

    var g = ctx.createLinearGradient(0, 0, W, 0);
    g.addColorStop(0, colorAt(0, n, acc));
    g.addColorStop(0.5, colorAt(Math.floor(n / 2), n, acc));
    g.addColorStop(1, colorAt(n - 1, n, acc));

    function side(sign) {
      ctx.beginPath();
      ctx.moveTo(0, mid);
      for (var i = 0; i < pts.length; i++) {
        var p = pts[i];
        if (i === 0) { ctx.lineTo(p.x, mid - sign * p.y); continue; }
        var q = pts[i - 1];
        var mx = (q.x + p.x) / 2;
        ctx.quadraticCurveTo(mx, mid - sign * q.y, mx, mid - sign * (q.y + p.y) / 2);
        ctx.quadraticCurveTo(mx, mid - sign * p.y, p.x, mid - sign * p.y);
      }
      ctx.lineTo(W, mid);
      ctx.closePath();
    }

    ctx.fillStyle = g;
    ctx.globalAlpha = 0.9;
    side(1); ctx.fill();
    side(-1); ctx.fill();
    ctx.globalAlpha = 1;

    ctx.strokeStyle = g;
    ctx.lineWidth = 1.6;
    ctx.beginPath();
    for (var k = 0; k < pts.length; k++) {
      var pt = pts[k];
      if (k === 0) { ctx.moveTo(pt.x, mid - pt.y); continue; }
      var prev = pts[k - 1];
      var cx = (prev.x + pt.x) / 2;
      ctx.quadraticCurveTo(cx, mid - prev.y, cx, mid - (prev.y + pt.y) / 2);
      ctx.quadraticCurveTo(cx, mid - pt.y, pt.x, mid - pt.y);
    }
    ctx.stroke();
  }

  var specSkip = false;
  function frame() {
    raf = 0;
    /* 省电档/播放页隐藏：彻底停掉 rAF，打开播放页或恢复时 start() 会重新拉起 */
    if (document.body.classList.contains('perf-lite') || !npShown()) return;
    var keep = wantsFrame();
    if (keep) raf = requestAnimationFrame(frame);
    /* 自动降档/省电分级：隔帧画，频谱帧率减半（只留给还会继续跑的帧） */
    if (keep && (document.body.classList.contains('perf-down') || document.body.classList.contains('perf-eco'))) {
      specSkip = !specSkip;
      if (specSkip) return;
    }
    if (!W || !H) return;

    var acc = accent();
    ctx.clearRect(0, 0, W, H);

    ctx.fillStyle = 'rgba(255,255,255,.08)';
    ctx.fillRect(0, H / 2 - 1, W, 2);

    for (var i = 0; i < DATA; i++) {
      var t = live ? target[i] : 0;
      cur[i] += (t - cur[i]) * (t > cur[i] ? 0.55 : 0.18);
      bmax[i] = Math.max(bmax[i] * 0.997, t, 0.004);
    }
    var gm = 0.05;
    for (var gi = 0; gi < DATA; gi++) if (bmax[gi] > gm) gm = bmax[gi];
    GMAX += (gm - GMAX) * (gm > GMAX ? 0.35 : 0.02);
    for (var pi = 0; pi < DATA; pi++) {
      peak[pi] = Math.max(peak[pi] * 0.94, Math.min(1, cur[pi] / (GMAX * 1.02)));
    }

    var n = cfg.mode === 'bars' ? 32 : cfg.bars;
    if (cfg.mode === 'wave') drawWave(cfg.bars, acc);
    else drawBars(n, acc, cfg.mode === 'dense');
  }

  function stop() { if (raf) { cancelAnimationFrame(raf); raf = 0; } }
  function start() {
    if (raf || !npShown() || document.body.classList.contains('perf-lite')) return;
    raf = requestAnimationFrame(frame);
  }

  window.addEventListener('resize', resize);

  try {
    if (window.chrome && chrome.webview) {
      chrome.webview.addEventListener('message', function (e) {
        var m = e.data;
        /* 省电档：隐藏时停、恢复时先量尺寸再启动；暂停状态也会先画一帧静止基线 */
        if (m && m.type === 'perf') {
          if (m.on) stop();
          else { resize(); start(); }
          return;
        }
        if (!m || m.type !== 'spectrum') return;
        if (m.on === false) { live = false; return; }
        live = true;
        if (m.bands && m.bands.length) {
          /* 宿主现在给 64 段：段数变了就把缓冲重建一遍，别拿 32 段的桶硬装 */
          if (m.bands.length !== DATA) {
            DATA = m.bands.length;
            target = new Float32Array(DATA);
            cur = new Float32Array(DATA);
            bmax = new Float32Array(DATA);
            peak = new Float32Array(DATA);
            for (var bi2 = 0; bi2 < DATA; bi2++) bmax[bi2] = 0.01;
          }
          for (var i = 0; i < DATA; i++) {
            var v = m.bands[i] || 0;
            target[i] = v < 0 ? 0 : (v > 1.6 ? 1.6 : v);
          }
        }
        start();
      });
    }
  } catch (err) {}

  np = document.getElementById('nowPlaying');
  if (np && window.MutationObserver) {
    new MutationObserver(function () {
      if (!np.hidden) { resize(); start(); }
      else stop();
    }).observe(np, { attributes: true, attributeFilter: ['hidden', 'data-npmode'] });
  }

  function syncUI() {
    var ms = document.querySelectorAll('[data-spmode]');
    for (var i = 0; i < ms.length; i++) ms[i].classList.toggle('is-on', ms[i].dataset.spmode === cfg.mode);
    var ns = document.querySelectorAll('[data-spbars]');
    for (var j = 0; j < ns.length; j++) ns[j].classList.toggle('is-on', Number(ns[j].dataset.spbars) === cfg.bars);
    var cs = document.querySelectorAll('[data-spcolor]');
    for (var k = 0; k < cs.length; k++) cs[k].classList.toggle('is-on', cs[k].dataset.spcolor === cfg.color);
    var sc = document.getElementById('npSpecScale');
    if (sc) sc.value = String(cfg.scale);
    var scn = document.getElementById('npSpecScaleNum');
    if (scn) scn.textContent = Math.round(cfg.scale * 100) + '%';
  }

  window.DMSpectrum = {
    get bands() { var a = []; for (var i = 0; i < DATA; i++) a.push(Math.round(target[i] * 1000) / 1000); return a; },
    get cfg() { return { mode: cfg.mode, bars: cfg.bars, scale: cfg.scale, color: cfg.color }; },
    setMode: function (v) { if (['bars', 'dense', 'wave'].indexOf(v) >= 0) { cfg.mode = v; save(); syncUI(); } },
    setBars: function (v) { v = Number(v); if (v >= 32 && v <= 64) { cfg.bars = v; save(); syncUI(); } },
    setScale: function (v) { v = Number(v); if (v >= 0.5 && v <= 1.8) { cfg.scale = v; save(); syncUI(); } },
    setColor: function (v) { if (['theme', 'accent', 'rainbow'].indexOf(v) >= 0) { cfg.color = v; save(); syncUI(); } },
    resize: resize,
    get live() { return live; }
  };

  resize();
  start();
  syncUI();
})();