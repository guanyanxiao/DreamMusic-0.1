/* ==================================================================
   梦之音乐 · 播放页形态与整页歌词（np-lyrics.js）
   ------------------------------------------------------------------
   播放页两种形态：
     disc  —— 封面变黑胶盘，播放时旋转（默认）
     lyric —— 经典歌词页，整页跟随进度滚动，当前行吃强调色
   迷你形态交给宿主窗口（播放条上的按钮），这里不重复做。

   歌词不另开一套解析：直接读 window.Lyrics.lines()，
   和首页那几行、桌面歌词共用同一份数据。
   ================================================================== */
(function () {
  'use strict';

  var view = document.getElementById('nowPlaying');
  var list = document.getElementById('npLyricList');
  if (!view || !list) return;

  var KEY = 'dm.npmode';
  var MODES = { disc: 1, poster: 1, lyric: 1, immersive: 1, blob: 1 };
  var LYR_MODES = { lyric: 1, immersive: 1, blob: 1 };
  var mode = 'disc';
  try {
    var saved = localStorage.getItem(KEY);
    if (MODES[saved]) mode = saved;
  } catch (e) {}
  /* 老版本把「唱片 / 封面」存成两个形态，这里统一收进舞台页 */
  if (mode === 'poster') mode = 'disc';

  function lsGet(k, d) { try { var v = localStorage.getItem(k); return v === null ? d : v; } catch (e) { return d; } }
  function lsSet(k, v) { try { localStorage.setItem(k, v); } catch (e) {} }
  function isStage() { return mode === 'disc' || mode === 'poster'; }
  function drawerOpen() { return view.classList.contains('has-drawer'); }

  var lastKey = '';
  var lastIdx = -1;
  var lastEf = '';
  var askedPath = '';
  var off = 0;          /* 歌词层已经上移多少像素 */
  var userOff = 0;      /* 用户手动滚动叠加的位移 */
  var userUntil = 0;    /* 手动滚动的有效期，过期后慢慢跟回当前行 */
  var posterTxt = '';

  function applyMode(m, persist) {
    if (m === 'poster') m = 'disc';
    mode = MODES[m] ? m : 'disc';
    view.dataset.npmode = mode;
    view.dataset.stage = effStage();   /* 切到沉浸/光斑时要随手把分栏收掉 */
    var btns = view.querySelectorAll('[data-npmode]');
    for (var i = 0; i < btns.length; i++) {
      btns[i].classList.toggle('is-on', btns[i].dataset.npmode === mode);
    }
    if (persist !== false) {
      try { localStorage.setItem(KEY, mode); } catch (e) {}
    }
    if (LYR_MODES[mode] || drawerOpen()) { lastKey = ''; paint(); }
    refitLyric();
    if (mode === 'poster') { posterTxt = ''; paint(); }
    var closeBtn = document.getElementById('npClose');
    if (closeBtn) closeBtn.title = (mode === 'immersive') ? '退出沉浸，回到播放页' : '收起（Esc）';
  }

  /* 封面形状：封面（方形）走 poster，其余四种走 disc，布局完全一样 */
  function applyDiscStyle(id) {
    var ok = { square: 1, hole: 1, plain: 1, vinyl: 1, label: 1 };
    if (!ok[id]) return;
    lsSet('dm.disc', id);
    view.dataset.disc = id;
    applyMode(id === 'square' ? 'poster' : 'disc', true);
    paintChips();
    try { document.dispatchEvent(new CustomEvent('dm:disc', { detail: id })); } catch (e) {}
  }
  function paintChips() {
    var cs = view.querySelectorAll('[data-dpick]');
    for (var i = 0; i < cs.length; i++) {
      cs[i].classList.toggle('is-on', cs[i].dataset.dpick === (view.dataset.disc || 'square'));
    }
  }
  view.dataset.disc = lsGet('dm.disc', 'square');
  paintChips();

  /* 舞台两种排布：center=竖排居中；split=左封面 + 右信息列（标题/歌手/歌词/频谱/进度/按钮） */
  var stageLayout = lsGet('dm.stagelayout', 'center') === 'split' ? 'split' : 'center';
  /* 分栏时队列/文字/频谱/布局四个键挪到右列右上角，底部那一行只留「收藏 · 播放键 · 音量」 */
  var STYLE_BTN_IDS = ['npLyricPanel', 'npTextBtn', 'npSpecBtn', 'npLayoutBtn'];
  function placeStyleBar() {
    /* 样式键已经统一放在顶栏，分栏不再单独搬动 */
  }

  /* 沉浸 / 光斑是全幅形态（三个光团铺满整屏、歌词压在中间），分栏那套
     「左封面右信息」的网格会把它们挤成半屏、歌词跨过进度条，所以这两种形态一律按居中排 */
  function effStage() {
    return (mode === 'immersive' || mode === 'blob') ? 'center' : stageLayout;
  }

  function applyStageLayout(v, persist) {
    stageLayout = v === 'split' ? 'split' : 'center';
    view.dataset.stage = effStage();
    placeStyleBar();
    var lb = document.getElementById('npLayoutBtn');
    if (lb) {
      var eff = effStage();
      lb.classList.toggle('is-on', eff === 'split');
      lb.title = mode === 'immersive' || mode === 'blob'
        ? '沉浸 / 光斑固定整屏排版，分栏只在舞台形态生效'
        : (eff === 'split' ? '舞台布局：左右分栏（点击回居中）' : '舞台布局：居中（点击切左封面右信息）');
    }
    if (persist !== false) lsSet('dm.stagelayout', stageLayout);
    lastKey = '';
    paint();
    if (typeof syncArtSize === 'function') syncArtSize();
  }
  view.dataset.stage = effStage();

  /* 歌词文字浮层：字号 / 对齐 / 特效 / 字体，和设置页共用同一批键 */
  function applyTextPrefs() {
    view.style.setProperty('--np-fs', lsGet('dm.npfsize', '1'));
    view.setAttribute('data-lyralign', lsGet('dm.npalign', 'center'));
    view.setAttribute('data-lyreffect', lsGet('dm.npeffect', 'none'));
    var f = lsGet('dm.npfont', '');
    if (f) { view.style.setProperty('--np-font', '"' + f + '"'); view.setAttribute('data-npfont', '1'); }
    else { view.style.removeProperty('--np-font'); view.removeAttribute('data-npfont'); }
    var fs = document.getElementById('npFs');
    var fsNum = document.getElementById('npFsNum');
    var font = document.getElementById('npFont');
    if (fs) fs.value = lsGet('dm.npfsize', '1');
    if (fsNum) fsNum.textContent = Number(lsGet('dm.npfsize', '1')).toFixed(2) + '×';
    if (font) font.value = f;
    var als = view.querySelectorAll('[data-al]');
    for (var i = 0; i < als.length; i++) als[i].classList.toggle('is-on', als[i].dataset.al === view.getAttribute('data-lyralign'));
    var efs = view.querySelectorAll('[data-ef]');
    for (var j = 0; j < efs.length; j++) efs[j].classList.toggle('is-on', efs[j].dataset.ef === view.getAttribute('data-lyreffect'));
  }
  applyTextPrefs();

  view.addEventListener('click', function (e) {
    var b = e.target.closest ? e.target.closest('[data-npmode]') : null;
    if (b && b !== view) { applyMode(b.dataset.npmode, true); return; }
    var c = e.target.closest ? e.target.closest('[data-dpick]') : null;
    if (c) { applyDiscStyle(c.dataset.dpick); return; }
    if (e.target.closest && e.target.closest('[data-al]')) {
      lsSet('dm.npalign', e.target.closest('[data-al]').dataset.al);
      applyTextPrefs(); return;
    }
    if (e.target.closest && e.target.closest('[data-ef]')) {
      lsSet('dm.npeffect', e.target.closest('[data-ef]').dataset.ef);
      applyTextPrefs(); return;
    }
  });

  /* 歌词面板 / 文字浮层的开关 */
  var panelBtn = document.getElementById('npLyricPanel');
  var dw = document.getElementById('npDrawer');
  var dwTrack = document.getElementById('npDTrack');
  var dwRail = document.getElementById('npDRail');
  var dwQueue = document.getElementById('npDQueue');
  var dwList = document.getElementById('npDList');

  function dwFill() {
    if (!dw || dw.hidden) return;
    var items = [];
    try { items = state.items || []; } catch (e) { items = []; }
    var cur = -1;
    try { cur = state.index; } catch (e) {}
    var rows = items.map(function (t, i) {
      var on = i === cur ? ' class="is-on"' : '';
      return '<li' + on + ' data-di="' + i + '"><span class="np__dq-i">' + (i + 1) + '</span>' +
        '<span class="np__dq-t">' + esc(t.title || '') + '</span>' +
        '<span class="np__dq-a">' + esc(t.artist || '') + '</span></li>';
    }).join('');
    if (dwQueue) dwQueue.innerHTML = rows || '<li class="np__dq-empty">队列是空的</li>';
    if (dwList) {
      var all = [];
      try { all = state.library || []; } catch (e) {}
      dwList.innerHTML = all.length
        ? all.map(function (t, i) {
          return '<li data-li="' + i + '"><span class="np__dq-i">' + (i + 1) + '</span>' +
            '<span class="np__dq-t">' + esc(t.title || '') + '</span>' +
            '<span class="np__dq-a">' + esc(t.artist || '') + '</span></li>';
        }).join('')
        : '<li class="np__dq-empty">曲库还没扫出来</li>';
    }
  }

  /* 右侧面板的关闭：按钮切换 / 点面板外面 / Esc，三条路都能关 */
  function closeDrawer() {
    if (!dw || dw.hidden) return;
    dw.hidden = true;
    view.classList.remove('has-drawer');
    lastKey = '';
    paint();
    if (typeof syncArtSize === 'function') syncArtSize();
  }
  function openDrawer() {
    if (!dw) return;
    dw.hidden = false;
    view.classList.add('has-drawer');
    lastKey = '';
    var t = track(); if (t) askLyric(t);
    dwFill();
    paint();
    if (typeof syncArtSize === 'function') syncArtSize();
  }
  document.addEventListener('click', function (e) {
    if (!dw || dw.hidden) return;
    var t = e.target;
    if (t && t.closest && (t.closest('#npDrawer') || t.closest('#npLyricPanel') || t.closest('.np__bar'))) return;
    closeDrawer();
  }, true);
  document.addEventListener('keydown', function (e) {
    if (e.key === 'Escape') closeDrawer();
  });
  /* 面板自己的叉号，省得找不到关的地方 */
  (function () {
    var tabs = document.getElementById('npDTabs');
    if (!tabs || document.getElementById('npDClose')) return;
    var cb = document.createElement('button');
    cb.id = 'npDClose';
    cb.className = 'np__dclose';
    cb.title = '关闭面板';
    cb.innerHTML = '<svg viewBox="0 0 24 24"><path d="M6 6l12 12M18 6 6 18"/></svg>';
    cb.addEventListener('click', closeDrawer);
    tabs.appendChild(cb);
  })();

  if (panelBtn && dw) panelBtn.addEventListener('click', function () {
    if (dw.hidden) openDrawer(); else closeDrawer();
  });

  if (dw) {
    dw.addEventListener('click', function (e) {
      var tab = e.target.closest('[data-dtab]');
      if (tab) {
        dw.querySelectorAll('[data-dtab]').forEach(function (b) {
          b.classList.toggle('is-on', b === tab);
        });
        var k = tab.dataset.dtab;
        if (dwRail) dwRail.hidden = k !== 'lyric';
        if (dwQueue) dwQueue.hidden = k !== 'queue';
        if (dwList) dwList.hidden = k !== 'list';
        if (k !== 'lyric') dwFill();
        else paint();
        return;
      }
      var row = e.target.closest('[data-di]') || e.target.closest('[data-li]');
      if (row && window.send) {
        // 队列里的行 = 直接跳到那一首；曲库里的行 = 以全库为队列播这一首
        if (row.dataset.di != null) {
          var qi = Number(row.dataset.di);
          if (isFinite(qi)) send('select', { value: qi });
        } else {
          var li = Number(row.dataset.li);
          if (isFinite(li)) send('play-lib', { value: li });
        }
      }
    });
  }
  var textBtn = document.getElementById('npTextBtn');
  var textBox = document.getElementById('npText');
  if (textBtn && textBox) textBtn.addEventListener('click', function () {
    textBox.hidden = !textBox.hidden;
    var sp = document.getElementById('npSpecPop');
    if (!textBox.hidden && sp) sp.hidden = true;
  });

  /* 频谱面板：样式 / 条数 / 高低 / 配色，改动立刻落到画布上并存起来 */
  var specBtn = document.getElementById('npSpecBtn');
  var specPop = document.getElementById('npSpecPop');
  if (specBtn && specPop) specBtn.addEventListener('click', function () {
    specPop.hidden = !specPop.hidden;
    if (textBox) textBox.hidden = true;
  });
  if (specPop) {
    specPop.addEventListener('click', function (e) {
      if (!window.DMSpectrum) return;
      var a = e.target.closest && e.target.closest('[data-spmode]');
      if (a) { DMSpectrum.setMode(a.dataset.spmode); return; }
      var b2 = e.target.closest && e.target.closest('[data-spbars]');
      if (b2) { DMSpectrum.setBars(b2.dataset.spbars); return; }
      var c2 = e.target.closest && e.target.closest('[data-spcolor]');
      if (c2) { DMSpectrum.setColor(c2.dataset.spcolor); return; }
    });
    var sc = document.getElementById('npSpecScale');
    if (sc) sc.addEventListener('input', function () {
      if (window.DMSpectrum) DMSpectrum.setScale(sc.value);
    });
  }

  /* 舞台排布切换：居中 ⇄ 左封面右信息 */
  var layoutBtn = document.getElementById('npLayoutBtn');
  if (layoutBtn) layoutBtn.addEventListener('click', function () {
    applyStageLayout(stageLayout === 'split' ? 'center' : 'split', true);
  });
  applyStageLayout(stageLayout, false);

  /* 专注模式：进度条 + 底部那一整行（收藏/外挂键/播放键/音量）一起收起，只留歌词 */
  var FOCUS_KEY = 'dm.npfocus';
  function applyFocus(persist) {
    var on = lsGet(FOCUS_KEY, 'off') === 'on';
    view.dataset.focus = on ? 'on' : 'off';
    var b = document.getElementById('npFocusBtn');
    if (b) {
      b.title = on ? '退出专注模式（显示进度条和底部按钮）' : '专注模式：隐藏进度条和底部按钮';
      b.setAttribute('aria-pressed', on ? 'true' : 'false');
      b.classList.toggle('is-on', on);
    }
    if (persist) lsSet(FOCUS_KEY, on ? 'on' : 'off');
    refitLyric();
  }

  /* 换形态 / 开关专注 / 改字号之后，布局要重新量一遍再对中；
     容器尺寸变化有一帧的延迟，所以补几次，避免「正在唱的那句」卡在偏低的位置 */
  function refitLyric() {
    [40, 160, 380, 720].forEach(function (t) { setTimeout(recenter, t); });
  }
  var focusBtn = document.getElementById('npFocusBtn');
  if (focusBtn) focusBtn.addEventListener('click', function () {
    lsSet(FOCUS_KEY, lsGet(FOCUS_KEY, 'off') === 'on' ? 'off' : 'on');
    applyFocus(true);
    lastKey = '';
    paint();
  });
  applyFocus(false);

  /* 歌词容器的尺寸一变（换形态、开关专注、窗口缩放）就立刻重新对中，
     不然会停在按旧尺寸算出来的位置上，看着就是「唱到的那句偏下」 */
  try {
    if (window.ResizeObserver) {
      var ro = new ResizeObserver(function () { recenter(); });
      var ly = document.getElementById('npLyric');
      if (ly) ro.observe(ly);
      ro.observe(view);
    }
  } catch (e) {}

  /* 封面形状这五个小键：挂在 document 捕获阶段，不依赖外层元素是否吃得到指针 */
  document.addEventListener('click', function (e) {
    var c = e.target && e.target.closest ? e.target.closest('[data-dpick]') : null;
    if (c) { applyDiscStyle(c.dataset.dpick); peekChips(); }
  }, true);

  /* 鼠标从封面往下移到形状键这段路上不能提前收起，留 420ms 缓冲 */
  (function () {
    var art = document.querySelector('.np__art');
    var pick = document.getElementById('npArtPick');
    if (!art || !pick) return;
    var t = 0;
    function open() { clearTimeout(t); pick.classList.add('is-open'); }
    function close(ms) {
      clearTimeout(t);
      t = setTimeout(function () { pick.classList.remove('is-open'); }, ms);
    }
    art.addEventListener('mouseenter', open);
    art.addEventListener('mouseleave', function () { close(420); });
    pick.addEventListener('mouseenter', open);
    pick.addEventListener('mouseleave', function () { close(220); });
  })();

  /* 形状键平时藏起来，鼠标上封面才浮出；刚切完形状先亮 1.5 秒 */
  var peekT = 0;
  function peekChips() {
    var el = document.getElementById('npArtPick');
    if (!el) return;
    el.classList.add('is-peek');
    clearTimeout(peekT);
    peekT = setTimeout(function () { el.classList.remove('is-peek'); }, 1500);
  }
  var fsInput = document.getElementById('npFs');
  if (fsInput) fsInput.addEventListener('input', function () {
    lsSet('dm.npfsize', String(fsInput.value));
    view.style.setProperty('--np-fs', fsInput.value);
    var n = document.getElementById('npFsNum');
    if (n) n.textContent = Number(fsInput.value).toFixed(2) + '×';
  });
  var fontInput = document.getElementById('npFont');
  if (fontInput) fontInput.addEventListener('change', function () {
    lsSet('dm.npfont', String(fontInput.value || '').trim());
    applyTextPrefs();
  });

  function esc(s) {
    return String(s).replace(/[&<>"]/g, function (c) {
      return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c];
    });
  }

  function track() {
    try { return state.track || null; } catch (e) { return null; }
  }
  function posMs() {
    try {
      if (typeof state.positionMs === 'number') {
        if (typeof window.DMLyricMs === 'function') return window.DMLyricMs();
        return (typeof window.DMPosMs === 'function') ? window.DMPosMs() : state.positionMs;
      }
      return 0;
    } catch (e) { return 0; }
  }
  function isPlaying() {
    try { return !!state.playing; } catch (e) { return false; }
  }

  /* 封面卡片形态：右侧只露两行歌词（当前行 + 下一行），跟播放页大字歌词共用一份数据 */
  function paintPoster() {
    var t = track();
    if (t) askLyric(t);

    var L = window.Lyrics;
    var lines = (L && typeof L.lines === 'function') ? (L.lines() || []) : [];
    var ms = posMs();
    var idx = -1;
    for (var i = 0; i < lines.length; i++) {
      if (lines[i].t <= ms) idx = i;
      else break;
    }
    var cur = idx >= 0 && lines[idx] ? lines[idx].text : '';
    var nxt = lines[idx + 1] ? lines[idx + 1].text : '';
    var all = cur + '\n' + nxt;
    if (all === posterTxt) return;
    posterTxt = all;
    var el = document.getElementById('posterLyr');
    if (!el) return;
    el.innerHTML = cur ? (esc(cur) + (nxt ? '<br>' + esc(nxt) : '')) : '';
  }

  function askLyric(t) {
    var p = t && (t.path || t.file);
    if (!p || p === askedPath) return;
    askedPath = p;
    try {
      if (window.chrome && chrome.webview) chrome.webview.postMessage({ cmd: 'lyric', path: p });
    } catch (e) {}
  }

  function paint() {
    if (view.hidden) return;
    /* 省电档：主窗口收起来了，歌词没人看，直接跳过这一次重排（回来时会立刻重画） */
    if (document.body.classList.contains('perf-lite')) return;

    /* 手动翻看超时：每 200ms 收一点，慢慢滑回跟唱位置 */
    if (userOff !== 0 && userUntil && Date.now() > userUntil) {
      userOff *= 0.55;
      if (Math.abs(userOff) < 1) { userOff = 0; userUntil = 0; }
    }

    view.classList.toggle('is-playing', isPlaying());

    if (!LYR_MODES[mode] && !drawerOpen() && !(isStage() && stageLayout === 'split')) {
      if (mode === 'poster') paintPoster();
      return;
    }

    var t = track();
    if (t) askLyric(t);

    var L = window.Lyrics;
    var lines = (L && typeof L.lines === 'function') ? (L.lines() || []) : [];
    var ms = posMs();

    var idx = -1;
    for (var i = 0; i < lines.length; i++) {
      if (lines[i].t <= ms) idx = i;
      else break;
    }

    var efNow = view.getAttribute('data-lyreffect') || 'none';
    if (efNow !== lastEf) { lastEf = efNow; lastKey = ''; }
    var key = lines.length + '|' + idx + '|' + (lines.length ? lines[0].text + '#' + lines[lines.length - 1].text : '');
    /* 一次跨两行以上＝跳转（拖进度条、点歌词）。这种时候不能让列表慢慢滑过去：
       动画那半秒画面上还是旧的那几句，听着就是"歌词跟不上"。 */
    var jumped = lastIdx >= 0 && Math.abs(idx - lastIdx) > 1;
    lastIdx = idx;
    if (key !== lastKey) {
      lastKey = key;
      if (!lines.length) {
        list.innerHTML = '<div class="np__lyric-empty">暂无歌词</div>';
        list.style.transform = 'translateY(0)';
        list.style.height = '100%';
        list.style.paddingTop = '';
        list.style.paddingBottom = '';
        list.dataset.pad = '0';
        if (dwTrack) { dwTrack.innerHTML = '<div class="np__dq-empty">这一首没有歌词</div>'; }
        return;
      }
      var html = '';
      for (var k = 0; k < lines.length; k++) {
        var cls = 'npl';
        if (k === idx) cls += ' is-cur';
        else if (Math.abs(k - idx) === 1) cls += ' is-near';
        var inner = esc(lines[k].text);
        /* 逐字特效：这一行有字级时间戳才拆字；没有就让它整行高亮，不冒充满 */
        if (k === idx && perChar() && typeof window.DMLyricCharHtml === 'function' &&
            lines[k].w && lines[k].w.length > 1) {
          cls += ' is-pc';
          inner = window.DMLyricCharHtml(lines[k].text);
        }
        html += '<div class="' + cls + '" data-i="' + k + '">' + inner + '</div>';
      }
      list.innerHTML = html;
      list.style.height = '';
      if (dwTrack) dwTrack.innerHTML = html;
    }

    /* 滚到当前行居中：用 offsetTop（布局位置，与 transform 无关）算绝对目标，
       往上推（负值）；第一行之前不外露，所以封顶 0。
       用户手动滚过之后（userOff），在原来的位置上叠加，松手 4 秒后慢慢跟回当前行。 */
    centerBox(list.parentElement, list, jumped);
    if (dwTrack) centerBox(dwRail, dwTrack, jumped);

    /* 当前行逐字：和首页卡、歌词页吃同一个 lineProgress。
       只有真实字级时间戳才点 data-k 走扫光，只有整句戳就整句高亮——不按行宽平均扫。 */
    var curEl = list.querySelector('.npl.is-cur');
    if (curEl && idx >= 0 && lines[idx]) {
      var pr = (typeof window.DMLyricProgress === 'function')
        ? window.DMLyricProgress(lines[idx], lines[idx + 1] ? lines[idx + 1].t : 0, ms)
        : null;
      if (curEl.classList.contains('is-pc')) {
        /* 逐字：已唱到的字点亮，剩下的是未唱色；不再挂扫光 */
        delete curEl.dataset.k;
        if (typeof window.DMLyricSungOf === 'function') {
          var sung = window.DMLyricSungOf(lines[idx], ms);
          if (sung >= 0) window.DMLyricMarkChars(curEl, sung);
        }
      } else if (pr && pr.w) {
        curEl.dataset.k = '1';
        curEl.style.setProperty('--p', pr.p.toFixed(3));
      } else {
        delete curEl.dataset.k;
      }
    }
  }

  function centerBox(box, track, instant) {
    if (!box || !track) return;
    var c = track.querySelector('.npl.is-cur');
    if (!c) return;

    /* 先按容器高度补上下留白：没有留白时，开头和结尾的那几句根本滚不到中间 */
    var pad = Math.round((box.clientHeight / 2 + 40) / (scaleOf(track) || 1));
    if (track.dataset.pad !== String(pad)) {
      track.style.paddingTop = pad + 'px';
      track.style.paddingBottom = pad + 'px';
      track.dataset.pad = String(pad);
    }

    var br = box.getBoundingClientRect();
    var scale = scaleOf(track);

    /* 目标位置：默认容器正中；光斑 / 沉浸 / 专注模式是全屏歌词，对准窗口正中 */
    var targetY = br.top + br.height / 2;
    var np = document.getElementById('nowPlaying');
    if (np && (np.dataset.npmode === 'blob' || np.dataset.npmode === 'immersive' || np.dataset.focus === 'on')) {
      var hr = np.getBoundingClientRect();
      targetY = hr.top + hr.height / 2;
      if (targetY < br.top) targetY = br.top;
      if (targetY > br.bottom) targetY = br.bottom;
    }

    var extra = (track === list) ? userOff : 0;
    /* 用 offsetTop（布局坐标，不受过渡动画影响）算绝对落点，别拿正在动的
       getBoundingClientRect 做增量，否则切换形态那一瞬间会算歪并卡住 */
    var y = (targetY - br.top) / scale - (c.offsetTop + c.offsetHeight / 2) + extra;
    /* 不再做上下钳制：容器已经按「半个容器高」补了空白，
       再钳就会被 scrollHeight 和 zoom 的单位差卡住，最后几句只能停在底部 */
    track.dataset.ty = y.toFixed(1);
    if (instant) {
      /* 跳转：把过渡临时关掉，一步到位，下一帧再还回 CSS 里的动画 */
      var keep = track.style.transition;
      track.style.transition = 'none';
      track.style.transform = 'translateY(' + y.toFixed(1) + 'px)';
      void track.offsetHeight;
      track.style.transition = keep || '';
    } else {
      track.style.transform = 'translateY(' + y.toFixed(1) + 'px)';
    }

    /* 兜底：刚重建 DOM / 刚切形态时 offsetTop 可能是旧值，位移会算歪，
       出现"整块歌词错位、正在唱的那句在屏幕外"。按真实几何再校一次。 */
    var cr = c.getBoundingClientRect(), vr = box.getBoundingClientRect();
    if (cr.top < vr.top + 4 || cr.bottom > vr.bottom - 4) {
      var y2 = (targetY - vr.top) / scale - (c.offsetTop + c.offsetHeight / 2) + extra;
      track.dataset.ty = y2.toFixed(1);
      track.style.transition = 'none';
      track.style.transform = 'translateY(' + y2.toFixed(1) + 'px)';
      void track.offsetHeight;
      track.style.transition = '';
    }
  }

  /* 播放页字号倍率是 zoom 实现的，里面的 offsetTop 是「缩放前」的坐标，
     而 translateY 也会被 zoom 一起放大，所以位移要按实际缩放比换算 */
  function scaleOf(track) {
    var el = track.querySelector('.npl');
    if (!el || !el.offsetHeight) return 1;
    var s = el.getBoundingClientRect().height / el.offsetHeight;
    return (s > 0 && isFinite(s)) ? s : 1;
  }  try { window.__dmCenterBox = centerBox; } catch (e) {}

  /* ==================================================================
     歌词可点可滚：点哪一行就跳到那一行，滚轮 / 拖动能上下翻看
     —— 手动翻看期间不跟唱，松手 4 秒后自动滚回当前行。
     ================================================================== */

  function perChar() {
    return typeof window.DMLyricPerChar === 'function' ? window.DMLyricPerChar() : false;
  }

  function lyricWrap() { return list.parentElement; }

  function recenter() {
    try {
      if (typeof window.__dmCenterBox === 'function') window.__dmCenterBox(list.parentElement, list);
    } catch (e) {}
  }

  function clampUser() {
    var box = lyricWrap();
    if (!box) return;
    var min = Math.min(0, box.clientHeight - list.scrollHeight);
    /* 往下翻最多露出列表顶部的留白（半屏），再往下就是空的了 */
    var max = Math.round(box.clientHeight / 2 + 40);
    if (userOff > max) userOff = max;
    if (userOff < min) userOff = min;
  }

  function nudge(dy) {
    var box = lyricWrap();
    if (!box) return;
    var min = Math.min(0, box.clientHeight - list.scrollHeight);
    if (min >= 0) return;               /* 词少到不用滚 */
    userOff -= dy;
    clampUser();
    userUntil = Date.now() + 6000;
    recenter();
    try { if (window.DMFrameKick) window.DMFrameKick(); } catch (e) {}
  }

  function seekLine(i) {
    var L = window.Lyrics;
    var lines = (L && typeof L.lines === 'function') ? (L.lines() || []) : [];
    var ln = lines[i];
    if (!ln || typeof ln.t !== 'number') return;
    /* 扣掉歌词偏移再跳，并让宿主重建输出链（flush） */
    window.DMSeekMs(Math.max(0, ln.t - window.DMLyricOffValue()), true);
    userOff = 0;
    userUntil = 0;
    lastKey = '';
    paint();
  }

  /* 点歌词行 = 跳转（disc / lyric / immersive 三个形态共用同一份列表） */
  view.addEventListener('click', function (e) {
    var n = e.target.closest ? e.target.closest('.npl[data-i]') : null;
    if (!n) return;
    seekLine(parseInt(n.getAttribute('data-i'), 10));
  });

  /* 滚轮翻看：整个播放页都能滚，不用先把鼠标挪到歌词上；
     但鼠标在播放队列/曲目列表抽屉上时归抽屉自己滚，不能把背景歌词带着走 */
  view.addEventListener('wheel', function (e) {
    if (e.target && e.target.closest && e.target.closest('.np__drawer')) return;
    var box = lyricWrap();
    if (!box || !view.contains(e.target) || !list.querySelector('.npl')) return;
    var min = Math.min(0, box.clientHeight - list.scrollHeight);
    if (min >= 0) return;
    e.preventDefault();
    var d = e.deltaY;
    if (e.deltaMode === 1) d *= 32;        /* 按行滚的鼠标（部分驱动）换成像素 */
    else if (e.deltaMode === 2) d *= box.clientHeight;
    nudge(d);
  }, { passive: false });

  /* 按住往上/往下拖，也能翻看；松手后 4 秒回位 */
  (function dragScroll() {
    var box = lyricWrap();
    if (!box) return;
    var down = false, startY = 0, startOff = 0, moved = false;
    box.addEventListener('pointerdown', function (e) {
      if (e.button !== 0) return;
      if (!e.target.closest || !e.target.closest('.npl')) return;
      if (Math.min(0, box.clientHeight - list.scrollHeight) >= 0) return;
      down = true; moved = false; startY = e.clientY; startOff = userOff;
    });
    box.addEventListener('pointermove', function (e) {
      if (!down) return;
      var dy = e.clientY - startY;
      if (!moved && Math.abs(dy) < 4) return;
      if (!moved) { moved = true; try { box.setPointerCapture(e.pointerId); } catch (err) {} }
      userOff = startOff + dy;
      clampUser();
      userUntil = Date.now() + 4000;
      recenter();
      try { if (window.DMFrameKick) window.DMFrameKick(); } catch (e) {}
    });
    function up() { down = false; if (moved) userUntil = Date.now() + 4000; }
    box.addEventListener('pointerup', up);
    box.addEventListener('pointercancel', up);
    /* 拖完别把 click 当成跳转 */
    box.addEventListener('click', function (e) {
      if (moved) { moved = false; e.stopPropagation(); e.preventDefault(); }
    }, true);
  })();

  function npWantsFrame() {
    if (view.hidden) return false;
    if (isPlaying()) return true;
    return userOff !== 0;
  }

  window.DMFrameLoop(paint, npWantsFrame);

  /* 播放页自己的字体下拉：宿主发来过一次字体表就填上 */
  try {
    if (window.chrome && chrome.webview) {
      chrome.webview.addEventListener('message', function (e) {
        var m = e.data;
        if (!m || m.type !== 'fonts' || !m.list) return;
        var dl = document.getElementById('npFList');
        if (!dl) return;
        dl.innerHTML = m.list.slice(0, 1200).map(function (n) {
          return '<option value="' + String(n).replace(/&/g, '&amp;').replace(/"/g, '&quot;') + '"></option>';
        }).join('');
      });
      chrome.webview.postMessage({ cmd: 'fonts' });
    }
  } catch (e) {}

  /* 打开播放页时立刻对一次，免得等 200ms 才出词 */
  var openBtn = document.getElementById('btnExpand');
  if (openBtn) openBtn.addEventListener('click', function () { setTimeout(paint, 30); });
  document.getElementById('btnNowPlaying')?.addEventListener('click', function () { setTimeout(paint, 30); });

  /* ===== 顶栏重排：模式四键收进托盘、样式键上移、收藏单独提到最左 ===== */
  (function reorganizeBar() {
    var bar = document.querySelector('.np__bar');
    var modes = document.getElementById('npModes');
    var tools = document.querySelector('.np__tools');
    var row = document.querySelector('.np__row');
    var like = document.getElementById('npLike');
    var queueBtn = document.getElementById('npQueueBtn');
    if (!bar || !modes || !tools) return;

    var trayBtn = document.createElement('button');
    trayBtn.id = 'npModeBtn';
    trayBtn.className = 'np__modebtn';
    trayBtn.title = '播放页形态';
    trayBtn.innerHTML = '<span id="npModeName">舞台</span><svg viewBox="0 0 24 24"><path d="M7 10l5 5 5-5"/></svg>';
    bar.insertBefore(trayBtn, modes);
    modes.classList.add('np__modes--tray');

    function label() {
      var on = modes.querySelector('.seg__btn.is-on');
      var n = document.getElementById('npModeName');
      if (n && on) n.textContent = on.textContent;
    }
    new MutationObserver(label).observe(modes, { subtree: true, attributes: true, attributeFilter: ['class'] });
    label();
    trayBtn.addEventListener('click', function (e) {
      e.stopPropagation();
      var open = !modes.classList.contains('is-open');
      if (open) {
        var r = trayBtn.getBoundingClientRect();
        modes.style.position = 'fixed';
        modes.style.left = Math.round(r.left) + 'px';
        modes.style.right = 'auto';
        modes.style.top = Math.round(r.bottom + 6) + 'px';
      }
      modes.classList.toggle('is-open', open);
    });

    if (queueBtn) bar.insertBefore(tools, queueBtn); else bar.appendChild(tools);
    if (like && row) row.insertBefore(like, row.firstChild);

    /* 窗口三键永远钉在最右上角 */
    var winbtns = document.getElementById('npWinBtns');
    if (winbtns && winbtns.parentElement === bar) bar.appendChild(winbtns);

    /* 右上角那个播放队列键和这里的面板键重复，去掉一个，只留样式区里的入口 */
    if (queueBtn) queueBtn.remove();

    /* 舞台本来就在显示歌词，面板里那个"歌词"页签纯属多余，删掉，默认落到播放队列 */
    var tabs = document.getElementById('npDTabs');
    if (tabs) {
      var lyricTab = tabs.querySelector('[data-dtab="lyric"]');
      if (lyricTab) lyricTab.remove();
      var rail = document.getElementById('npDRail');
      if (rail) rail.hidden = true;
      var first = tabs.querySelector('[data-dtab="queue"]');
      if (first) {
        tabs.querySelectorAll('[data-dtab]').forEach(function (b) { b.classList.toggle('is-on', b === first); });
        var q = document.getElementById('npDQueue');
        var l = document.getElementById('npDList');
        if (q) q.hidden = false;
        if (l) l.hidden = true;
      }
    }
  })();

  /* 播放页顶栏也能拖窗口、双击最大化（和主页标题栏一致） */
  (function npBarDrag() {
    var bar = document.querySelector('.np__bar');
    if (!bar || !window.send) return;
    bar.addEventListener('mousedown', function (e) {
      if (e.button !== 0) return;
      if (e.target.closest && e.target.closest('button, .np__modes--tray, .np__tools, #npModes')) return;
      send('drag');
      document.body.classList.add('is-dragging-win');
      var clear = function () {
        document.body.classList.remove('is-dragging-win');
        window.removeEventListener('mouseup', clear);
        window.removeEventListener('blur', clear);
      };
      window.addEventListener('mouseup', clear);
      window.addEventListener('blur', clear);
    });
    bar.addEventListener('dblclick', function (e) {
      if (e.target.closest && e.target.closest('button, .np__modes--tray')) return;
      send('window', { action: 'max' });
    });
  })();

  /* 沉浸模式里左上角那个键是"退出沉浸"，退回播放页（舞台），不是关掉播放页 */
  document.addEventListener('click', function (e) {
    var btn = e.target.closest ? e.target.closest('#npClose') : null;
    if (!btn) return;
    if (view.getAttribute('data-npmode') !== 'immersive') return;
    e.preventDefault();
    e.stopPropagation();
    applyMode('disc', true);
  }, true);

  /* 所有播放页浮层：点外面就收（和首页卡片一致） */
  document.addEventListener('click', function (e) {
    var t = e.target;
    if (!t || !t.closest) return;
    var modes = document.getElementById('npModes');
    if (modes && modes.classList.contains('is-open') && !t.closest('#npModes') && !t.closest('#npModeBtn')) {
      modes.classList.remove('is-open');
    }
    var tb = document.getElementById('npText');
    if (tb && !tb.hidden && !t.closest('#npText') && !t.closest('#npTextBtn')) tb.hidden = true;
    var sp = document.getElementById('npSpecPop');
    if (sp && !sp.hidden && !t.closest('#npSpecPop') && !t.closest('#npSpecBtn')) sp.hidden = true;
  }, true);

  /* 封面/唱片：宽高由 JS 算同一个值写死，任何布局、任何面板开合都不许变椭圆 */
  function syncArtSize() {
    var art = document.querySelector('.np__art');
    if (!art) return;
    var vh = window.innerHeight;
    var s = (view.dataset.stage === 'split') ? Math.min(vh * 0.46, 340) : Math.min(vh * 0.40, 380);
    var col = document.querySelector('.np__artcol');
    if (col && col.clientWidth) s = Math.min(s, col.clientWidth - 6);
    s = Math.max(140, Math.round(s));
    if (art.style.width !== s + 'px') art.style.width = s + 'px';
    if (art.style.height !== s + 'px') art.style.height = s + 'px';
  }
  var artTimer = 0;
  function syncArtTimer() {
    if (view.hidden) {
      if (artTimer) { clearInterval(artTimer); artTimer = 0; }
      return;
    }
    syncArtSize();
    if (!artTimer) artTimer = setInterval(syncArtSize, 500);
  }
  window.addEventListener('resize', function () { if (!view.hidden) syncArtSize(); });
  /* 不用 ResizeObserver：写尺寸会引起祖先尺寸变化，会触发 loop warning；
     隐藏时停掉 500ms 定时器，打开播放页再按需启动 */
  try {
    new MutationObserver(syncArtTimer).observe(view, { attributes: true, attributeFilter: ['hidden'] });
  } catch (e) {}
  window.addEventListener('load', syncArtTimer);
  setTimeout(syncArtSize, 60);
  setTimeout(syncArtSize, 700);
  syncArtTimer();

  window.DMNpLyric = {
    applyMode: applyMode,
    setDisc: applyDiscStyle,
    setStage: applyStageLayout,
    toggleDrawer: function () { var b = document.getElementById('npLyricPanel'); if (b) b.click(); },
    get mode() { return mode; },
    get stage() { return stageLayout; },
    get drawer() { return drawerOpen(); }
  };
  applyMode(mode, false);
})();