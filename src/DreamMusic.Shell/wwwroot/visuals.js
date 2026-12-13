/* ==================================================================
   梦之音乐 · 视觉层（visuals.js）
   ------------------------------------------------------------------
   背景四态 / 12 套配色预设 / 毛玻璃强度 / 歌词字号倍率。

   设计约束：
     · 不接管主题（themes.js）与材质（profiles.js）；选预设时只临时
       覆写 --theme-accent / --bg1 / --bg2，一旦切主题就自动退回"跟随主题"。
     · 全部状态落在 localStorage 的 dm.* 键上，导出预设文件时天然带上。
     · clear 档（真窗口透明）不参与背景四态，壁纸仍归 profile 管。
   ================================================================== */
(function () {
  'use strict';

  var K = {
    bg: 'dm.bgmode',
    pal: 'dm.palette',
    glass: 'dm.glass',
    lyr: 'dm.lyrScale'
  };

  var MODES = [
    { id: 'blur', name: '封面模糊', desc: '当前曲目封面铺满、重度模糊' },
    { id: 'gradient', name: '渐变', desc: '两段色斜向过渡' },
    { id: 'aurora', name: '极光动效', desc: '三团光缓慢漂移' },
    { id: 'solid', name: '纯色', desc: '只用一块底色，最省电' }
  ];

  /* 12 套色板：bg1/bg2 给背景，accent 给按钮与高亮 */
  var PALETTES = [
    { id: 'aurora', name: '极光', bg1: '#0F2027', bg2: '#2C5364', accent: '#5EFCE8' },
    { id: 'sunset', name: '落日', bg1: '#41295A', bg2: '#F0765A', accent: '#FFD27D' },
    { id: 'deepsea', name: '深海', bg1: '#020B24', bg2: '#0B3D91', accent: '#4FC3F7' },
    { id: 'forest', name: '森林', bg1: '#0B2A1F', bg2: '#1F6B4A', accent: '#9BF0B8' },
    { id: 'violet', name: '紫夜', bg1: '#1A1033', bg2: '#4A2380', accent: '#FF7AD9' },
    { id: 'mocha', name: '摩卡', bg1: '#2B1D16', bg2: '#6A4331', accent: '#F0C38E' },
    { id: 'neon', name: '霓虹', bg1: '#06060F', bg2: '#240B4F', accent: '#00F0FF' },
    { id: 'ink', name: '墨黑', bg1: '#0A0A0A', bg2: '#262626', accent: '#FFFFFF' },
    { id: 'sakura', name: '樱花', bg1: '#FFDDE8', bg2: '#E8A5C4', accent: '#C2185B', light: true },
    { id: 'lavender', name: '薰衣草', bg1: '#EFE6FF', bg2: '#C9B6FF', accent: '#6A3CD6', light: true },
    { id: 'mint', name: '薄荷', bg1: '#E8FFF6', bg2: '#B7F0D8', accent: '#0E8A63', light: true },
    { id: 'paper', name: '纸张', bg1: '#F6F1E7', bg2: '#E5DCC8', accent: '#B5482A', light: true }
  ];

  function read(k, d) {
    try {
      var v = localStorage.getItem(k);
      return v === null ? d : v;
    } catch (e) { return d; }
  }
  function write(k, v) {
    try { localStorage.setItem(k, v); } catch (e) {}
  }

  var st = {
    bg: read(K.bg, 'blur'),
    pal: read(K.pal, ''),
    glass: Math.max(0, Math.min(40, Number(read(K.glass, '12')) || 0)),
    lyr: Math.max(0.8, Math.min(1.7, Number(read(K.lyr, '1')) || 1))
  };
  if (!MODES.some(function (m) { return m.id === st.bg; })) st.bg = 'blur';

  function paletteOf(id) {
    for (var i = 0; i < PALETTES.length; i++) if (PALETTES[i].id === id) return PALETTES[i];
    return null;
  }

  /* ---------- 应用：背景模式 ---------- */
  function applyBg() {
    document.body.dataset.bgmode = st.bg;
  }

  /* ---------- 应用：配色预设 ----------
     只管"底色那一层"：bg1/bg2 与明暗。强调色由 app.js 的 applyCoverAccent()
     统一算（跟随主题=色板自带、跟随封面、自定义），这里不再碰 --theme-accent，
     否则两边都写同一个变量，会互相刷掉。 */
  var applying = false;
  var booted = false;

  function applyPalette() {
    var b = document.body;
    var p = paletteOf(st.pal);
    applying = true;
    b.dataset.palette = p ? p.id : '';
    var rs = b.style;
    if (p) {
      rs.setProperty('--bg1', p.bg1);
      rs.setProperty('--bg2', p.bg2);
      b.classList.toggle('light', !!p.light);
    } else {
      rs.removeProperty('--bg1');
      rs.removeProperty('--bg2');
      /* 交还给主题的明暗 */
      try {
        var cur = window.DMTheme && window.DMTheme.current;
        var t = cur && window.DMTheme.list.filter(function (x) { return x.id === cur; })[0];
        if (t) b.classList.toggle('light', t.mode === 'light');
      } catch (e) {}
    }
    applying = false;
    try {
      if (typeof applyCoverAccent === 'function') applyCoverAccent();
      if (typeof drawWave === 'function') drawWave();
    } catch (e) {}
    markCards();
  }

  /* ---------- 应用：毛玻璃 ---------- */
  function applyGlass() {
    var on = st.glass > 0;
    document.body.dataset.glass = on ? 'on' : 'off';
    document.body.style.setProperty('--glass-px', st.glass + 'px');
  }

  /* ---------- 应用：歌词字号 ---------- */
  function applyLyr() {
    document.body.style.setProperty('--lyr-scale', st.lyr.toFixed(2));
    try { document.dispatchEvent(new CustomEvent('dm:lyric-scale')); } catch (e) {}
    try { if (window.DMHomeLyric && DMHomeLyric.reset) DMHomeLyric.reset(); } catch (e) {}
  }

  /* 当前播放页形态：问播放页模块，拿不到就读存储 */
  function npMode() {
    try {
      if (window.DMNpLyric && DMNpLyric.mode) return DMNpLyric.mode === 'poster' ? 'disc' : DMNpLyric.mode;
    } catch (e) {}
    var m = read('dm.npmode', 'disc');
    return m === 'poster' ? 'disc' : m;
  }

  /* ---------- 播放页歌词：对齐 / 特效 / 字体 ---------- */
  var NP_ALIGNS = [['left', '靠左'], ['center', '居中'], ['right', '靠右']];
  var NP_EFFECTS = [['none', '无'], ['bounce', '跳动'], ['hue', '变色'], ['both', '跳动+变色']];
  var sysFonts = [];

  function npAlign() {
    var v = read('dm.npalign', 'center');
    return NP_ALIGNS.some(function (a) { return a[0] === v; }) ? v : 'center';
  }
  function npEffect() {
    var v = read('dm.npeffect', 'none');
    return NP_EFFECTS.some(function (a) { return a[0] === v; }) ? v : 'none';
  }
  function npFont() { return read('dm.npfont', ''); }

  /* 统一把三个开关写到 #nowPlaying 上，CSS 按属性选规则 */
  function applyNpStyle() {
    var np = document.getElementById('nowPlaying');
    if (!np) return;
    np.setAttribute('data-lyralign', npAlign());
    np.setAttribute('data-lyreffect', npEffect());
    var f = npFont();
    if (f) {
      np.style.setProperty('--np-font', '"' + f + '"');
      np.setAttribute('data-npfont', '1');
    } else {
      np.style.removeProperty('--np-font');
      np.removeAttribute('data-npfont');
    }
  }

  function escHtml(s) {
    return String(s).replace(/&/g, '&amp;').replace(/</g, '&lt;').replace(/"/g, '&quot;');
  }

  function fontOptions() {
    return sysFonts.map(function (n) {
      return '<option value="' + escHtml(n) + '"></option>';
    }).join('');
  }

  /* 宿主把本机字体表发过来一次，够用就存着 */
  try {
    if (window.chrome && chrome.webview) {
      chrome.webview.addEventListener('message', function (e) {
        var m = e.data;
        if (!m || m.type !== 'fonts' || !m.list) return;
        sysFonts = m.list.slice(0, 1200);
        var dl = document.getElementById('npFontList');
        if (dl) dl.innerHTML = fontOptions();
        var hint = document.getElementById('npFontHint');
        if (hint) hint.textContent = '已读到本机 ' + sysFonts.length + ' 个字体，输入几个字就能筛。';
      });
      /* 页面脚本加载得比宿主 ready 早，先问可能被丢掉，所以每隔一会儿再问，拿到就停 */
      var fontTry = 0;
      var fontTimer = setInterval(function () {
        if (sysFonts.length || ++fontTry > 8) { clearInterval(fontTimer); return; }
        try { chrome.webview.postMessage({ cmd: 'fonts' }); } catch (e2) {}
      }, 900);
      try { chrome.webview.postMessage({ cmd: 'fonts' }); } catch (e2) {}
    }
  } catch (e3) {}

  /* ---------- 应用：播放页唱片样式 ---------- */
  var DISCS = [
    { id: 'square', name: '方形封面', desc: '就是一张大圆角封面，最干净，标题和歌手压在下面。' },
    { id: 'hole', name: '中心开孔', desc: '整张封面裁成圆盘，中心挖一个唱片孔，最像"封面压成的唱片"。' },
    { id: 'plain', name: '封面圆盘', desc: '同样圆盘但不挖孔，封面纹理完整，看着更干净。' },
    { id: 'vinyl', name: '黑胶外圈', desc: '外圈是带沟槽的黑胶，中间缩成一块圆形封面，播放时整盘一起转。' },
    { id: 'label', name: '黑胶圆标', desc: '黑胶沟槽更宽，中间只留一小块封面并用强调色描一圈，像唱片中心的标签。' }
  ];
  var disc = read('dm.disc', 'square');
  if (!DISCS.some(function (d) { return d.id === disc; })) disc = 'square';

  function discDesc() {
    for (var i = 0; i < DISCS.length; i++) if (DISCS[i].id === disc) return DISCS[i].desc;
    return DISCS[0].desc;
  }
  function applyDisc() {
    var np = document.getElementById('nowPlaying');
    if (np) np.dataset.disc = disc;
  }

  /* ---------- 封面模糊：轮询当前封面 ---------- */
  var lastCover = null;
  function syncCover() {
    var cov = null;
    try { cov = state && state.cover; } catch (e) {}
    if (cov === lastCover) return;
    lastCover = cov;
    var b = document.body;
    if (cov) {
      b.style.setProperty('--bg-cover', 'url("' + cov + '")');
      b.dataset.bgcover = '1';
    } else {
      b.style.removeProperty('--bg-cover');
      b.dataset.bgcover = '0';
    }
  }
  setInterval(syncCover, 700);

  /* ---------- 设置页区块 ---------- */
  function markCards() {
    var cards = document.querySelectorAll('.pal-card');
    for (var i = 0; i < cards.length; i++) {
      cards[i].classList.toggle('is-on', (cards[i].dataset.palId || '') === st.pal);
    }
    var seg = document.querySelectorAll('[data-act^="bgmode:"]');
    for (var j = 0; j < seg.length; j++) {
      seg[j].classList.toggle('is-on', seg[j].dataset.act === 'bgmode:' + st.bg);
    }
    var rip = document.querySelectorAll('[data-act^="ripple:"]');
    var on = true;
    try { on = localStorage.getItem('dm.ripple') !== '0'; } catch (e) {}
    for (var k = 0; k < rip.length; k++) {
      rip[k].classList.toggle('is-on',
        (rip[k].dataset.act === 'ripple:1') === on);
    }
    var curRip = ripSet;
    try { if (window.DMRipple && DMRipple.preset) curRip = DMRipple.preset; } catch (e) {}
    ripSet = curRip;
    var pres = document.querySelectorAll('[data-act^="rippleset:"]');
    for (var m = 0; m < pres.length; m++) {
      pres[m].classList.toggle('is-on', pres[m].dataset.act === 'rippleset:' + curRip);
    }
    var customHint = document.getElementById('ripCustomHint');
    if (customHint) customHint.hidden = curRip !== 'custom';
    var dEl = document.getElementById('ripDesc');
    if (dEl && RIP_DESC[curRip] && dEl.textContent !== RIP_DESC[curRip]) dEl.textContent = RIP_DESC[curRip];

    var dcs = document.querySelectorAll('[data-act^="disc:"]');
    for (var n = 0; n < dcs.length; n++) {
      dcs[n].classList.toggle('is-on', dcs[n].dataset.act === 'disc:' + disc);
    }

    var nms = document.querySelectorAll('[data-act^="npmode:"]');
    var curNm = npMode();
    for (var q = 0; q < nms.length; q++) {
      nms[q].classList.toggle('is-on', nms[q].dataset.act === 'npmode:' + curNm);
    }

    var als = document.querySelectorAll('[data-act^="npalign:"]');
    var curAl = npAlign();
    for (var r = 0; r < als.length; r++) {
      als[r].classList.toggle('is-on', als[r].dataset.act === 'npalign:' + curAl);
    }
    var efs = document.querySelectorAll('[data-act^="npeffect:"]');
    var curEf = npEffect();
    for (var s2 = 0; s2 < efs.length; s2++) {
      efs[s2].classList.toggle('is-on', efs[s2].dataset.act === 'npeffect:' + curEf);
    }
  }

  /* 水波三档：文案说清楚"差在哪"，不然用户只看到三个名字 */
  var RIP_DESC = {
    low: '低性能：1/5 分辨率，划过是一道短促的水痕，点一下约 0.3~0.4 秒收干。核显、老机器、后台常开时用这档。',
    mid: '适中：默认档，尾巴 0.7~0.9 秒，清晰度和性能都够用。',
    high: '高能：1/2 分辨率，波纹更大更亮、扩散更远，尾巴 1.2~1.4 秒。独显或想看得爽时用。',
    custom: '自定义：下面四个滑杆你自己调。拖过任意一项就切到自定义，三个预设按钮不再高亮。'
  };
  var ripSet = 'mid';
  try { ripSet = localStorage.getItem('dm.ripset') || 'mid'; } catch (e) {}
  if (!RIP_DESC[ripSet]) ripSet = 'mid';

  /* 当前生效的四个数：优先问水波模块，模块没起来就按预设兜底 */
  function ripTune() {
    var fallback = { low: { damp: 0.84, amp: 380, rad: 1, res: 5 }, mid: { damp: 0.885, amp: 620, rad: 2, res: 3 }, high: { damp: 0.925, amp: 860, rad: 3, res: 2 } }[ripSet] || { damp: 0.885, amp: 620, rad: 2, res: 3 };
    try {
      if (window.DMRipple && DMRipple.tune) return DMRipple.tune;
    } catch (e) {}
    return fallback;
  }

  /* ---------- 两块 HTML：背景四档 / 配色预设色板 ----------
     数据和点击处理都在本文件，但排布归设置页「配色」区管：
     三层顺序 = 背景怎么画 → 什么底色 → 什么强调色。 */
  function bgRowHtml() {
    var modeName = '';
    MODES.forEach(function (m) { if (m.id === st.bg) modeName = m.desc; });
    /* 自定义背景图已导入时，背景四态在 CSS 里让位，这里同步说明 */
    var imgOwns = document.body.dataset.bgimg === '1';
    return '<div class="srow"><span>背景</span>' +
      '<div class="seg vseg4">' +
      MODES.map(function (m) {
        return '<button class="seg__btn' + (st.bg === m.id ? ' is-on' : '') + '" data-act="bgmode:' + m.id + '" title="' + m.desc + '">' + m.name + '</button>';
      }).join('') +
      '</div></div>' +
      '<p class="snote">当前：<b>' + modeName + '</b>。这一层最硬：它决定画面怎么画，下面的色板只能管颜色，盖不过它。封面模糊在 clear 档（真窗口透明）下不生效，那一档的壁纸是你自己导入的图。' +
      (imgOwns ? '现在材质是「自定义背景图」并且已导入图片，图优先铺满，这四档暂时不起作用；想按背景模式走，把材质换回别的。' : '') + '</p>';
  }

  function palGridHtml() {
    var cards = '<button class="pal-card' + (st.pal ? '' : ' is-on') + '" data-act="palette:" data-pal-id="">' +
      '<span class="pal-card__sw" style="background:linear-gradient(135deg,var(--theme-accent),var(--theme-surface-2))"></span>' +
      '<span class="pal-card__name">跟随主题</span>' +
      '<span class="pal-card__tag">现算</span>' +
      '</button>';
    cards += PALETTES.map(function (p) {
      return '<button class="pal-card' + (st.pal === p.id ? ' is-on' : '') + '" data-act="palette:' + p.id + '" data-pal-id="' + p.id + '">' +
        '<span class="pal-card__sw" style="background:linear-gradient(135deg,' + p.bg1 + ',' + p.bg2 + ');box-shadow:inset 0 0 0 1px rgba(255,255,255,.06)">' +
        '<i style="display:block;width:12px;height:12px;border-radius:50%;margin:9px auto 0;background:' + p.accent + '"></i></span>' +
        '<span class="pal-card__name">' + p.name + '</span>' +
        '<span class="pal-card__tag">' + (p.light ? '浅色' : '深色') + '</span>' +
        '</button>';
    }).join('');
    return '<div class="pal-grid">' + cards + '</div>';
  }

  function render() {
    /* 半透明材质按设计禁用一切 backdrop-filter，这一格对它无效，直接置灰讲清楚 */
    var glassOff = document.body.dataset.profile === 'translucent';

    return '<section class="sgroup">' +
      '<h2>质感与播放页</h2>' +
      '<p class="snote">材质（背景从哪来）在上一类「外观」里选；这里管玻璃厚度、歌词字号和播放页本身。</p>' +

      '<div class="ssub">质感</div>' +
      '<div class="srow"><span>毛玻璃</span>' +
      '<input type="range" min="0" max="40" step="1" value="' + st.glass + '" id="vGlass" class="srange"' + (glassOff ? ' disabled' : '') + ' />' +
      '<b class="tnum" id="vGlassNum">' + st.glass + 'px</b></div>' +
      '<p class="snote">' + (glassOff
        ? '当前材质是「半透明」，它按设计全程不碰 backdrop-filter（最省性能），这一格对它无效；想要模糊，就把材质换成「磨砂 Acrylic」。'
        : '0 就是关掉；越大越糊，面板也越透。侧栏、播放条、设置卡片和播放页一起跟着走。') + '</p>' +

      '<div class="srow"><span>歌词字号</span>' +
      '<input type="range" min="0.8" max="1.7" step="0.05" value="' + st.lyr + '" id="vLyr" class="srange" />' +
      '<b class="tnum" id="vLyrNum">' + st.lyr.toFixed(2) + '×</b></div>' +
      '<p class="snote">首页那几行歌词整体放大缩小，行太长时仍会自动缩字或折行，不会把字截掉。</p>' +

      '<div class="ssub">播放页</div>' +
      '<div class="srow"><span>形态</span>' +
      '<div class="seg seg--wrap">' +
      [['disc', '舞台'], ['lyric', '歌词'], ['immersive', '沉浸'], ['blob', '光斑']].map(function (m) {
        return '<button class="seg__btn' + (npMode() === m[0] ? ' is-on' : '') + '" data-act="npmode:' + m[0] + '">' + m[1] + '</button>';
      }).join('') +
      '</div></div>' +
      '<p class="snote">唱片和封面是同一个舞台页，只有封面形状不同：方形就是封面，其余四种是把封面压成唱片。播放页里鼠标放到封面上也能直接切，歌词面板、字号字体也在播放页里现调。</p>' +

      '<div class="ssub">播放页歌词</div>' +
      '<div class="srow"><span>对齐</span>' +
      '<div class="seg">' +
      NP_ALIGNS.map(function (a) {
        return '<button class="seg__btn' + (npAlign() === a[0] ? ' is-on' : '') + '" data-act="npalign:' + a[0] + '">' + a[1] + '</button>';
      }).join('') +
      '</div></div>' +

      '<div class="srow"><span>特效</span>' +
      '<div class="seg seg--wrap">' +
      NP_EFFECTS.map(function (a) {
        return '<button class="seg__btn' + (npEffect() === a[0] ? ' is-on' : '') + '" data-act="npeffect:' + a[0] + '">' + a[1] + '</button>';
      }).join('') +
      '</div></div>' +

      '<div class="srow"><span>字体</span>' +
      '<input class="sinput sinput--font" id="vNpFont" list="npFontList" spellcheck="false" placeholder="本机字体，输入几个字筛" value="' + escHtml(npFont()) + '" />' +
      '<datalist id="npFontList">' + fontOptions() + '</datalist>' +
      '<button class="btn btn--ghost" data-act="npfontclear">清空</button>' +
      '</div>' +
      '<p class="snote" id="npFontHint">字体取自你这台电脑已装的字体，不写就用主题默认。' +
      (sysFonts.length ? '已读到本机 ' + sysFonts.length + ' 个字体，输入几个字就能筛。' : '') + '</p>' +
      '<p class="snote">对齐和特效只管播放页的大字歌词（沉浸、光斑、歌词、封面的两行预览一起跟）；跳动是当前行上下弹一下，变色是当前行文字沿着色带流动。</p>' +

      '<div class="ssub">封面形状</div>' +
      '<div class="disc-grid">' +
      DISCS.map(function (d) {
        return '<button class="disc-pick' + (disc === d.id ? ' is-on' : '') + '" data-act="disc:' + d.id + '" title="' + d.desc + '">' +
          '<span class="disc-thumb"><i class="disc-thumb__cov"></i></span>' +
          '<span class="disc-pick__name">' + d.name + '</span>' +
          '</button>';
      }).join('') +
      '</div>' +
      '<p class="snote" id="discDesc">' + discDesc() + '</p>' +

      '<div class="ssub">水波</div>' +
      '<div class="srow"><span>鼠标涟漪</span>' +
      '<div class="seg"><button class="seg__btn" data-act="ripple:1">开启</button>' +
      '<button class="seg__btn" data-act="ripple:0">关闭</button></div></div>' +

      '<div class="srow"><span>预设</span>' +
      '<div class="seg seg--wrap">' +
      [['low', '低性能'], ['mid', '适中'], ['high', '高能']].map(function (p) {
        return '<button class="seg__btn' + (ripSet === p[0] ? ' is-on' : '') + '" data-act="rippleset:' + p[0] + '">' + p[1] + '</button>';
      }).join('') +
      '</div></div>' +
      '<p class="snote" id="ripDesc">' + RIP_DESC[ripSet] + '</p>' +

      '<div class="ssub">自己调<span class="snote" id="ripCustomHint" hidden> · 当前是自定义</span></div>' +
      '<div class="srow"><span>尾巴长短</span>' +
      '<input type="range" min="0.80" max="0.96" step="0.005" value="' + ripTune().damp + '" id="vRipDamp" class="srange" />' +
      '<b class="tnum" id="vRipDampNum">' + ripTune().damp.toFixed(3) + '</b></div>' +

      '<div class="srow"><span>点击强度</span>' +
      '<input type="range" min="100" max="1400" step="20" value="' + ripTune().amp + '" id="vRipAmp" class="srange" />' +
      '<b class="tnum" id="vRipAmpNum">' + ripTune().amp + '</b></div>' +

      '<div class="srow"><span>扩散范围</span>' +
      '<input type="range" min="1" max="6" step="1" value="' + ripTune().rad + '" id="vRipRad" class="srange" />' +
      '<b class="tnum" id="vRipRadNum">' + ripTune().rad + '</b></div>' +

      '<div class="srow"><span>模拟精度</span>' +
      '<input type="range" min="2" max="6" step="1" value="' + ripTune().res + '" id="vRipRes" class="srange" />' +
      '<b class="tnum" id="vRipResNum">1/' + ripTune().res + '</b></div>' +

      '<p class="snote">尾巴长短＝波纹停留多久，数值越小收得越快；点击强度＝按下那一下的水量；扩散范围＝一圈扰动铺多宽；模拟精度＝画布按几分之一分辨率算，1/2 最细也最吃性能，1/6 最省。</p>' +
      '<div class="srow"><span>调乱了</span>' +
      '<button class="btn btn--ghost" data-act="rippreset:mid">回到「适中」参数</button>' +
      '</div>' +
      '</section>';
  }

  /* ---------- 交互 ---------- */
  document.addEventListener('click', function (e) {
    var n = e.target.closest ? e.target.closest('[data-act]') : null;
    if (!n) return;
    var act = n.dataset.act || '';

    if (act.indexOf('bgmode:') === 0) {
      var v = act.slice(7);
      if (!MODES.some(function (m) { return m.id === v; })) return;
      st.bg = v; write(K.bg, v); applyBg(); markCards();
    } else if (act.indexOf('palette:') === 0) {
      st.pal = act.slice(8);
      write(K.pal, st.pal);
      applyPalette();
      markCards();
      /* 选色板只换"底色那一整套"，不去动强调色来源那三档：
         强调色选的是跟随封面/自定义时，仍以那一档为准（applyCoverAccent 会盖回来）。 */
    } else if (act.indexOf('ripple:') === 0) {
      var on = act.slice(7) === '1';
      write('dm.ripple', on ? '1' : '0');
      try { if (window.DMRipple) DMRipple.setEnabled(on); } catch (err) {}
      markCards();
    } else if (act.indexOf('npmode:') === 0) {
      var nm = act.slice(7);
      try { if (window.DMNpLyric) DMNpLyric.applyMode(nm, true); } catch (err) {}
      markCards();
    } else if (act.indexOf('npalign:') === 0) {
      var al = act.slice(8);
      if (!NP_ALIGNS.some(function (x) { return x[0] === al; })) return;
      write('dm.npalign', al);
      applyNpStyle();
      markCards();
    } else if (act.indexOf('npeffect:') === 0) {
      var ef = act.slice(9);
      if (!NP_EFFECTS.some(function (x) { return x[0] === ef; })) return;
      write('dm.npeffect', ef);
      applyNpStyle();
      markCards();
    } else if (act === 'npfontclear') {
      write('dm.npfont', '');
      var fi = document.getElementById('vNpFont');
      if (fi) fi.value = '';
      applyNpStyle();
    } else if (act.indexOf('disc:') === 0) {
      var did = act.slice(5);
      if (!DISCS.some(function (x) { return x.id === did; })) return;
      disc = did;
      write('dm.disc', did);
      applyDisc();
      try { if (window.DMNpLyric && DMNpLyric.setDisc) DMNpLyric.setDisc(did); } catch (err) {}
      var dd = document.getElementById('discDesc');
      if (dd) dd.textContent = discDesc();
      markCards();
    } else if (act.indexOf('rippleset:') === 0) {
      var pid = act.slice(10);
      if (!RIP_DESC[pid]) return;
      ripSet = pid;
      try { if (window.DMRipple) DMRipple.setPreset(pid); } catch (err) {}
      var d = document.getElementById('ripDesc');
      if (d) d.textContent = RIP_DESC[pid];
      syncRipSliders();
      markCards();
    } else if (act.indexOf('rippreset:') === 0) {
      var rid = act.slice(10);
      if (!RIP_DESC[rid] || rid === 'custom') return;
      ripSet = rid;
      try { if (window.DMRipple) DMRipple.setPreset(rid); } catch (err) {}
      var d2 = document.getElementById('ripDesc');
      if (d2) d2.textContent = RIP_DESC[rid];
      syncRipSliders();
      markCards();
    }
  });

  /* 把四个滑杆的位置和数字刷成"当前真实值" */
  function syncRipSliders() {
    var t = ripTune();
    var map = [
      ['vRipDamp', t.damp, t.damp.toFixed(3)],
      ['vRipAmp', t.amp, String(t.amp)],
      ['vRipRad', t.rad, String(t.rad)],
      ['vRipRes', t.res, '1/' + t.res]
    ];
    for (var i = 0; i < map.length; i++) {
      var el = document.getElementById(map[i][0]);
      var num = document.getElementById(map[i][0] + 'Num');
      if (el) el.value = map[i][1];
      if (num) num.textContent = map[i][2];
    }
  }

  document.addEventListener('input', function (e) {
    var t = e.target;
    if (!t || !t.id) return;
    if (t.id === 'vGlass') {
      st.glass = Number(t.value) || 0;
      applyGlass();
      write(K.glass, String(st.glass));
      var num = document.getElementById('vGlassNum');
      if (num) num.textContent = st.glass + 'px';
    } else if (t.id === 'vLyr') {
      st.lyr = Number(t.value) || 1;
      applyLyr();
      write(K.lyr, String(st.lyr));
      var num2 = document.getElementById('vLyrNum');
      if (num2) num2.textContent = st.lyr.toFixed(2) + '×';
    } else if (t.id === 'vRipDamp' || t.id === 'vRipAmp' || t.id === 'vRipRad' || t.id === 'vRipRes') {
      var opt = {};
      if (t.id === 'vRipDamp') opt.damp = Number(t.value);
      if (t.id === 'vRipAmp') opt.amp = Number(t.value);
      if (t.id === 'vRipRad') opt.rad = Number(t.value);
      if (t.id === 'vRipRes') opt.res = Number(t.value);
      try { if (window.DMRipple) DMRipple.setTune(opt); } catch (err) {}
      ripSet = 'custom';
      write('dm.ripset', 'custom');
      /* 自定义时把说明换成自定义那句，并把预设按钮全部取消高亮 */
      var d = document.getElementById('ripDesc');
      if (d) d.textContent = RIP_DESC.custom;
      var num = document.getElementById(t.id + 'Num');
      if (num) {
        num.textContent = t.id === 'vRipRes' ? '1/' + t.value
          : t.id === 'vRipDamp' ? Number(t.value).toFixed(3)
            : String(Math.round(Number(t.value)));
      }
      markCards();
    }
  });

  document.addEventListener('change', function (e) {
    var t = e.target;
    if (!t || t.id !== 'vNpFont') return;
    write('dm.npfont', String(t.value || '').trim());
    applyNpStyle();
  });

  /* 播放页里换了封面形状：设置页的选中态跟着变，别两处打架 */
  document.addEventListener('dm:disc', function (e) {
    var id = e && e.detail;
    if (!id) return;
    disc = id;
    applyDisc();
    markCards();
  });

  /* 切主题 → 预设退回「跟随主题」，否则两套色会打架 */
  document.addEventListener('dm:theme', function () {
    if (!booted) return;      /* 启动那次不算用户操作 */
    if (applying) return;
    if (!st.pal) return;
    st.pal = '';
    write(K.pal, '');
    applyPalette();
    markCards();
  });

  /* ---------- 启动 ----------
   必须等 themes.js 跑完再上色：它同步执行时会把 body 的明暗类按主题写一遍，
   我们若抢在前面，浅色预设会被它覆盖，dm:theme 事件还会顺手把预设清掉。 */
function boot() {
  booted = true;
  applyBg();
  applyPalette();
  applyGlass();
  applyLyr();
  applyDisc();
  applyNpStyle();
  syncCover();
}
if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot);
else setTimeout(boot, 0);

  window.DMVisual = {
    render: render,
    /* 设置页「配色」区按三层顺序调用这两块 */
    bgRow: bgRowHtml,
    palGrid: palGridHtml,
    /* 当前色板自带的强调色（没选色板就是 null），强调色由 app.js 统一决定听谁的 */
    accent: function () { var p = paletteOf(st.pal); return p ? p.accent : null; },
    get state() { return { bg: st.bg, pal: st.pal, glass: st.glass, lyr: st.lyr }; },
    setBg: function (id) { st.bg = id; write(K.bg, id); applyBg(); },
    setPalette: function (id) { st.pal = id; write(K.pal, id); applyPalette(); }
  };
})();