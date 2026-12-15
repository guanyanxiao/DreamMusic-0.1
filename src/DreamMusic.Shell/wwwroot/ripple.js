/* ==================================================================
   梦之音乐 · 鼠标水波（ripple.js）
   ------------------------------------------------------------------
   低分辨率波动方程 + 法线明暗。这一版把"水波手感"做成三档预设，
   样式、点击强度、衰减快慢、模拟分辨率一起换，不是只改一个数：

     低性能  S=5  1/5 分辨率，点一下 0.3~0.4 秒收干，老机器/核显用
     适中    S=3  默认档，尾巴 0.7~0.9 秒
     高能    S=2  1/2 分辨率，波纹更大更亮，尾巴 1.2~1.4 秒

   所有档位都保留"到临界点直接掐断"：峰值低于阈值连续若干帧就
   clearRect + 清数组，不在后台空转。
   ================================================================== */
(function () {
  'use strict';

  var cv = document.getElementById('ripple');
  if (!cv) return;
  var ctx = cv.getContext('2d', { alpha: true });

  var PRESETS = {
    low: {
      name: 'low', S: 5,
      damp: 0.80, stop: 6, quiet: 5,
      moveAmp: 62, moveSpeedAmp: 45, moveR: 1, minDist: 12,
      downAmp: 380, downR: 2,
      alphaScale: 1.05
    },
    mid: {
      name: 'mid', S: 3,
      damp: 0.885, stop: 4, quiet: 6,
      moveAmp: 88, moveSpeedAmp: 66, moveR: 2, minDist: 6,
      downAmp: 620, downR: 3,
      alphaScale: 1
    },
    high: {
      name: 'high', S: 2,
      damp: 0.925, stop: 3, quiet: 7,
      moveAmp: 120, moveSpeedAmp: 95, moveR: 3, minDist: 4,
      downAmp: 860, downR: 4,
      alphaScale: 1.15
    }
  };

  function readPref(k, d) {
    try {
      var v = localStorage.getItem(k);
      return v === null ? d : v;
    } catch (e) { return d; }
  }
  function writePref(k, v) {
    try { localStorage.setItem(k, String(v)); } catch (e) {}
  }

  /* 预设只是"起点"：用户拖过滑杆之后，四个数就按他自己的来。
     四个数分别对应：尾巴长短 / 点击强度 / 影响范围 / 模拟分辨率。 */
  function clonePreset(id) {
    var p = PRESETS[id] || PRESETS.mid;
    return {
      name: PRESETS[id] ? id : 'mid', S: p.S,
      damp: p.damp, stop: p.stop, quiet: p.quiet,
      moveAmp: p.moveAmp, moveSpeedAmp: p.moveSpeedAmp, moveR: p.moveR, minDist: p.minDist,
      downAmp: p.downAmp, downR: p.downR,
      alphaScale: p.alphaScale
    };
  }

  var setId = readPref('dm.ripset', 'mid');
  var cfg = clonePreset(setId);

  /* 自定义覆盖：只有用户拖过滑杆才会有这些键 */
  var tune = {
    damp: Number(readPref('dm.rip.damp', cfg.damp)),
    amp: Number(readPref('dm.rip.amp', cfg.downAmp)),
    rad: Number(readPref('dm.rip.rad', cfg.moveR)),
    res: Number(readPref('dm.rip.res', cfg.S))
  };
  if (!(tune.damp >= 0.80 && tune.damp <= 0.96)) tune.damp = cfg.damp;
  if (!(tune.amp >= 100 && tune.amp <= 1400)) tune.amp = cfg.downAmp;
  if (!(tune.rad >= 1 && tune.rad <= 6)) tune.rad = cfg.moveR;
  if (!(tune.res >= 2 && tune.res <= 6)) tune.res = cfg.S;

  function applyTune() {
    cfg.damp = tune.damp;
    cfg.downAmp = tune.amp;
    cfg.moveAmp = Math.round(tune.amp * 0.15);
    cfg.moveSpeedAmp = Math.round(tune.amp * 0.11);
    cfg.moveR = tune.rad;
    cfg.downR = Math.min(6, tune.rad + 1);
    cfg.S = tune.res;
    /* 尾巴压得越短，收尾阈值抬得越高，免得在尾巴上多拖一截 */
    cfg.stop = tune.damp < 0.87 ? 5 : 4;
    cfg.quiet = 6;
  }
  applyTune();

  var enabled = readPref('dm.ripple', '1') !== '0';

  var w = 0, h = 0;
  var a, b, img;
  var raf = 0, quiet = 0;
  var lastDisturb = 0, lastTail = 0;   /* 只用于自测：一次扰动到彻底收干用了多少毫秒 */

  function isLight() {
    return document.body.classList.contains('light');
  }
  function syncBlend() {
    cv.style.mixBlendMode = isLight() ? 'multiply' : 'screen';
  }

  function resize() {
    var S = cfg.S;
    w = Math.max(8, Math.ceil(window.innerWidth / S));
    h = Math.max(8, Math.ceil(window.innerHeight / S));
    cv.width = w;
    cv.height = h;
    a = new Float32Array(w * h);
    b = new Float32Array(w * h);
    img = ctx.createImageData(w, h);
    syncBlend();
  }

  function disturb(px, py, amp, r) {
    r = r || cfg.moveR;
    lastDisturb = performance.now();
    var S = cfg.S;
    var cx = Math.round(px / S), cy = Math.round(py / S);
    for (var y = -r; y <= r; y++) {
      for (var x = -r; x <= r; x++) {
        var X = cx + x, Y = cy + y;
        if (X < 1 || Y < 1 || X >= w - 1 || Y >= h - 1) continue;
        var d = Math.sqrt(x * x + y * y);
        if (d <= r) a[Y * w + X] += amp * (1 - d / (r + 1));
      }
    }
    start();
  }

  function step() {
    var damp = cfg.damp;
    for (var y = 1; y < h - 1; y++) {
      var i = y * w + 1;
      for (var x = 1; x < w - 1; x++, i++) {
        b[i] = ((a[i - 1] + a[i + 1] + a[i - w] + a[i + w]) * 0.5 - b[i]) * damp;
      }
    }
    var t = a; a = b; b = t;
  }

  function draw() {
    var d = img.data;
    var peak = 0;
    var light = isLight();
    var v = light ? 0 : 255;
    var gain = 1.5 * cfg.alphaScale;
    for (var y = 1; y < h - 1; y++) {
      var i = y * w + 1;
      for (var x = 1; x < w - 1; x++, i++) {
        var sh = (a[i - 1] - a[i + 1]) + (a[i - w] - a[i + w]);
        var m = Math.abs(a[i]);
        if (m > peak) peak = m;
        var o = i * 4;
        var k = Math.min(150, Math.abs(sh) * gain);
        if (k < 3) { d[o + 3] = 0; continue; }
        d[o] = d[o + 1] = d[o + 2] = v;
        d[o + 3] = sh > 0 ? k * (light ? 0.55 : 1) : k * (light ? 0.3 : 0.55);
      }
    }
    ctx.putImageData(img, 0, 0);
    return peak;
  }

  function frame() {
    raf = 0;
    step();
    var p = draw();
    quiet = p < cfg.stop ? quiet + 1 : 0;
    if (quiet > cfg.quiet) {
      ctx.clearRect(0, 0, w, h);
      a.fill(0); b.fill(0);
      lastTail = Math.round(performance.now() - lastDisturb);
      return;
    }
    raf = requestAnimationFrame(frame);
  }

  function start() {
    quiet = 0;
    if (!raf && enabled) raf = requestAnimationFrame(frame);
  }

  var lx = -1, ly = -1, lt = 0;
  window.addEventListener('pointermove', function (e) {
    if (!enabled) return;
    var now = performance.now();
    var dx = e.clientX - lx, dy = e.clientY - ly;
    var dist = Math.sqrt(dx * dx + dy * dy);
    if (lx >= 0 && dist < cfg.minDist) return;
    var speed = dist / Math.max(1, now - lt);
    disturb(e.clientX, e.clientY, cfg.moveAmp + Math.min(speed, 3) * cfg.moveSpeedAmp, cfg.moveR);
    lx = e.clientX; ly = e.clientY; lt = now;
  }, { passive: true });

  window.addEventListener('pointerdown', function (e) {
    if (enabled) disturb(e.clientX, e.clientY, cfg.downAmp, cfg.downR);
  }, { passive: true });

  window.addEventListener('resize', resize);
  document.addEventListener('dm:theme', syncBlend);

  try {
    new MutationObserver(syncBlend).observe(document.body, { attributes: true, attributeFilter: ['class'] });
  } catch (e) {}

  resize();

  window.DMRipple = {
    setEnabled: function (v) {
      enabled = !!v;
      if (!enabled) {
        cancelAnimationFrame(raf); raf = 0;
        ctx.clearRect(0, 0, w, h);
        a.fill(0); b.fill(0);
      }
    },
    /** 套预设：四个数一起回到该档的出厂值，并清掉自定义覆盖 */
    setPreset: function (id) {
      if (!PRESETS[id]) return;
      var p = PRESETS[id];
      tune.damp = p.damp;
      tune.amp = p.downAmp;
      tune.rad = p.moveR;
      tune.res = p.S;
      cfg = clonePreset(id);
      applyTune();
      cancelAnimationFrame(raf); raf = 0;
      writePref('dm.ripset', id);
      writePref('dm.rip.damp', tune.damp);
      writePref('dm.rip.amp', tune.amp);
      writePref('dm.rip.rad', tune.rad);
      writePref('dm.rip.res', tune.res);
      resize();
      ctx.clearRect(0, 0, w, h);
      a.fill(0); b.fill(0);
    },
    /** 单项调参：拖滑杆用，只改传进来的那一项 */
    setTune: function (o) {
      if (!o) return;
      if (o.damp != null) tune.damp = Math.max(0.80, Math.min(0.96, Number(o.damp)));
      if (o.amp != null) tune.amp = Math.max(100, Math.min(1400, Number(o.amp)));
      if (o.rad != null) tune.rad = Math.max(1, Math.min(6, Math.round(Number(o.rad))));
      if (o.res != null) tune.res = Math.max(2, Math.min(6, Math.round(Number(o.res))));
      var needResize = cfg.S !== tune.res;
      applyTune();
      writePref('dm.ripset', 'custom');
      writePref('dm.rip.damp', tune.damp);
      writePref('dm.rip.amp', tune.amp);
      writePref('dm.rip.rad', tune.rad);
      writePref('dm.rip.res', tune.res);
      if (needResize) {
        cancelAnimationFrame(raf); raf = 0;
        resize();
        ctx.clearRect(0, 0, w, h);
        a.fill(0); b.fill(0);
      }
    },
    get enabled() { return enabled; },
    get preset() { return readPref('dm.ripset', 'mid'); },
    get tune() { return { damp: tune.damp, amp: tune.amp, rad: tune.rad, res: tune.res }; },
    get lastTailMs() { return lastTail; },
    disturb: disturb
  };
})();