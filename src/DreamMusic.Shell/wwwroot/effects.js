/* ==================================================================
   体验层：对比度 / 视觉特效 / 界面缩放 / 进度条特效 / 歌词特效
           播放栏控件定制 / 点击封面行为 / 音乐库选项
   状态统一存在 localStorage 的 dm.exp 里；渲染设置页、应用效果、
   以及各处的“读一下当前值”都走 window.DMExp。
   ================================================================== */
(function () {
  var KEY = 'dm.exp';

  var CTL_KEYS = ['ab', 'eq', 'queue', 'mini', 'spec', 'sleep', 'lyrics', 'audioOut', 'immersive'];
  var CTL_DEFAULT = {
    ab: true, eq: true, queue: true, mini: false, spec: true,
    sleep: true, lyrics: true, audioOut: true, immersive: true
  };

  var DEFAULTS = {
    contrast: 'auto',      /* auto | normal | high */
    vfx: 'auto',           /* auto | full | reduced */
    perf: 'auto',          /* auto | high | eco 性能分级 */
    scale: 100,            /* 70 ~ 150 */
    seek: 'none',          /* none | wave | shake | flow | glow | flowshake */
    waveRainbow: true,     /* 蛇形波浪是否走七彩流光 */
    lyrCenter: false,
    karaoke: false,
    longNote: true,
    lyrColor: 'auto',
    cover: 'immersive',    /* immersive | info | none */
    ignoreArt: true,
    ctl: CTL_DEFAULT
  };

  var LCOLORS = {
    auto: null,
    white: '#ffffff',
    warm: '#ffe6c7',
    pink: '#ff9ecb',
    orange: '#ffb178',
    yellow: '#ffd76a',
    green: '#8ce5a7',
    cyan: '#7fe2df',
    blue: '#93b9ff',
    purple: '#c7a4ff',
    magenta: '#ff9be4',
    rainbow: 'rainbow'
  };

  /* 界面缩放的档位：加减一次跳一格，Ctrl+= / Ctrl+- 走同一套 */
  var scaleSteps = [70, 80, 90, 100, 110, 125, 150];

  var s = load();

  function load() {
    var raw = null;
    try { raw = JSON.parse(localStorage.getItem(KEY) || 'null'); } catch (e) { raw = null; }
    var o = {};
    for (var k in DEFAULTS) if (Object.prototype.hasOwnProperty.call(DEFAULTS, k)) o[k] = DEFAULTS[k];
    if (raw && typeof raw === 'object') {
      for (var k2 in DEFAULTS) {
        if (Object.prototype.hasOwnProperty.call(DEFAULTS, k2) && raw[k2] !== undefined && k2 !== 'ctl') o[k2] = raw[k2];
      }
      o.ctl = {};
      for (var i = 0; i < CTL_KEYS.length; i++) {
        var ck = CTL_KEYS[i];
        o.ctl[ck] = raw.ctl && raw.ctl[ck] !== undefined ? !!raw.ctl[ck] : CTL_DEFAULT[ck];
      }
    } else {
      o.ctl = {};
      for (var j = 0; j < CTL_KEYS.length; j++) o.ctl[CTL_KEYS[j]] = CTL_DEFAULT[CTL_KEYS[j]];
    }
    if (scaleSteps.indexOf(Number(o.scale)) < 0) o.scale = 100;
    o.scale = Number(o.scale);
    return o;
  }

  function save() {
    try { localStorage.setItem(KEY, JSON.stringify(s)); } catch (e) {}
  }

  /* 「自动」到底算完整还是精简：看这台机器给不给背景模糊。
     WebView2 基本都给，所以自动多数时候等于完整。 */
  function resolvedVfx() {
    if (s.vfx === 'full' || s.vfx === 'reduced') return s.vfx;
    var ok = false;
    try { ok = !!(window.CSS && CSS.supports && CSS.supports('backdrop-filter', 'blur(6px)')); } catch (e) { ok = false; }
    return ok ? 'full' : 'reduced';
  }

  function applyScale() {
    var z = s.scale / 100;
    try {
      document.documentElement.style.zoom = z === 1 ? '' : String(z);
    } catch (e) {}
  }

  function applyLyricColor() {
    var root = document.documentElement;
    var c = LCOLORS[s.lyrColor];
    document.body.dataset.lyriccolor = s.lyrColor;
    if (!c || c === 'rainbow') root.style.removeProperty('--lyr-hi');
    else root.style.setProperty('--lyr-hi', c);
  }

  /* 播放栏控件显隐一律走 body 上的词表 data-ctl，CSS 用 [data-ctl~="xxx"] 判。
   这样做的好处：播放栏里有些按钮是 JS 后插的（比如桌面歌词按钮），
   用 DOM 直接改 display 会漏掉后插的那一批，词表不会有这个问题。 */
  function applyCtl() {
    var on = [];
    for (var i = 0; i < CTL_KEYS.length; i++) if (s.ctl[CTL_KEYS[i]]) on.push(CTL_KEYS[i]);
    document.body.dataset.ctl = on.join(' ');
  }

  function apply() {
    var b = document.body;
    var v = resolvedVfx();
    b.dataset.contrast = s.contrast;
    b.dataset.vfx = v;
    b.dataset.vfxUser = s.vfx;
    b.dataset.perf = s.perf;
    b.classList.toggle('perf-eco', s.perf === 'eco');
    /* 手动选档后自动降档标记先摘掉，auto 档由帧循环自己再判 */
    if (s.perf !== 'auto') b.classList.remove('perf-down');
    b.dataset.seekfx = s.seek;
    b.dataset.seekrainbow = s.waveRainbow ? 'on' : 'off';
    b.dataset.karaoke = s.karaoke ? 'on' : 'off';
    b.dataset.longnote = s.longNote ? 'on' : 'off';
    b.dataset.lyrcenter = s.lyrCenter ? 'on' : 'off';
    b.dataset.coverclick = s.cover;
    applyScale();
    applyCtl();
    applyLyricColor();
    try { window.dispatchEvent(new CustomEvent('dm:exp', { detail: s })); } catch (e) {}
  }

  /* ---------------- 设置页片段 ---------------- */

  function segAct(act, val, label, on) {
    return '<button class="seg__btn' + (on ? ' is-on' : '') + '" data-act="' + act + ':' + val + '">' + label + '</button>';
  }

  function swRow(act, on, label, note) {
    return '<div class="swrow"><div class="swrow__txt"><b>' + label + '</b>' +
      (note ? '<span>' + note + '</span>' : '') + '</div>' +
      '<button class="sw" role="switch" aria-checked="' + (on ? 'true' : 'false') +
      '" data-act="' + act + '"><i></i></button></div>';
  }

  var CTL_LABEL = {
    ab: ['A-B 循环', '在播放增强面板里放一个 A-B 循环块'],
    eq: ['均衡器', '面板里的均衡器与预设'],
    queue: ['队列', '播放栏右侧的队列按钮'],
    mini: ['迷你播放器', '播放栏里的迷你窗口按钮'],
    spec: ['音质信息条', '正在播放旁边那条 HI-RES / 采样率'],
    sleep: ['睡眠定时器', '面板里的倒计时块与播放栏徽标'],
    lyrics: ['歌词', '桌面歌词按钮'],
    audioOut: ['音频输出', '音频信息弹层按钮'],
    immersive: ['沉浸式视图', '展开全屏播放界面']
  };

  var CTL_GLYPH = {
    ab: '<path d="M4 8h8a3 3 0 0 1 0 6H8"/><path d="m6 6-2 2 2 2"/><path d="m6 12-2 2 2 2"/>',
    eq: '<path d="M6 6v12M12 4v16M18 8v8"/><circle cx="6" cy="11" r="1.6"/><circle cx="12" cy="9" r="1.6"/><circle cx="18" cy="12" r="1.6"/>',
    queue: '<path d="M4 7h11M4 12h11M4 17h7"/><path d="M18 9v8"/>',
    mini: '<rect x="3" y="5" width="18" height="14" rx="2.5"/><rect x="11" y="11" width="8" height="6" rx="1.5"/>',
    spec: '<path d="M3 12h3l2.5-6 3 12 2.5-6h6"/>',
    sleep: '<path d="M20 14.5A8 8 0 0 1 9.5 4a8 8 0 1 0 10.5 10.5z"/>',
    lyrics: '<path d="M5 17h3M5 12h6M5 7h9"/><circle cx="17" cy="15" r="2.2"/><path d="M19.2 15V7l2 1"/>',
    audioOut: '<rect x="4" y="6" width="16" height="12" rx="2.5"/><path d="M4 11h16"/><circle cx="9" cy="15" r="1.2"/>',
    immersive: '<path d="M5 9V5h4M19 9V5h-4M5 15v4h4M19 15v4h-4"/>'
  };

  function previewStrip() {
    var on = CTL_KEYS.filter(function (k) { return s.ctl[k]; });
    if (!on.length) return '<div class="fxprev"><span class="fxprev__empty">全部关掉了</span></div>';
    return '<div class="fxprev">' + on.map(function (k) {
      return '<span class="fxprev__tile" title="' + CTL_LABEL[k][0] + '"><svg viewBox="0 0 24 24">' + CTL_GLYPH[k] + '</svg></span>';
    }).join('') + '</div>';
  }

  function pickRow(act, key, label, sub, on) {
    return '<button class="pick' + (on ? ' is-on' : '') + '" data-act="exp:' + act + ':' + key + '">' +
      '<i class="pick__dot"></i><span class="pick__txt"><b>' + label + '</b>' +
      (sub ? '<span>' + sub + '</span>' : '') + '</span></button>';
  }

  /* ---- 外观：对比度 + 视觉特效 + 界面缩放 ---- */
  function appearanceRows() {
    return '' +
      '<div class="srow srow--top"><span>对比度</span>' +
        '<div class="seg">' + segAct('exp:contrast', 'auto', '自动', s.contrast === 'auto') +
          segAct('exp:contrast', 'normal', '普通', s.contrast === 'normal') +
          segAct('exp:contrast', 'high', '高', s.contrast === 'high') + '</div></div>' +
      '<p class="snote">「高」把次要文字、描边和悬停底色都提亮，弱光下更费眼但看得清；「自动」按明暗主题给一个折中值。</p>' +

      '<div class="srow srow--top"><span>视觉特效</span>' +
        '<div class="seg">' + segAct('exp:vfx', 'auto', '自动', s.vfx === 'auto') +
          segAct('exp:vfx', 'full', '完整', s.vfx === 'full') +
          segAct('exp:vfx', 'reduced', '精简', s.vfx === 'reduced') + '</div></div>' +
      '<p class="snote">完整＝模糊、玻璃、光晕和氛围动画全开；精简＝每个表面都按平面画，不模糊也不发光。' +
        '自动的真假取决于这台机器给不给背景模糊，现在判成「' + (resolvedVfx() === 'full' ? '完整' : '精简') + '」。</p>' +

      '<div class="srow srow--top"><span>性能分级</span>' +
        '<div class="seg">' + segAct('exp:perf', 'auto', '自动', s.perf === 'auto') +
          segAct('exp:perf', 'high', '高画质', s.perf === 'high') +
          segAct('exp:perf', 'eco', '省电', s.perf === 'eco') + '</div></div>' +
      '<p class="snote">自动＝实测帧耗时，连续掉帧就关模糊阴影、频谱降帧；高画质不自动降级；省电＝20fps 并停掉模糊阴影。</p>' +

      '<div class="srow"><span>界面缩放</span>' +
        '<div class="stepper">' +
          '<button class="stepper__btn" data-act="exp:scale:-" aria-label="缩小">−</button>' +
          '<span class="stepper__val tnum">' + s.scale + ' %</span>' +
          '<button class="stepper__btn" data-act="exp:scale:+" aria-label="放大">+</button>' +
        '</div></div>' +
      '<p class="snote">缩放整个界面，快捷键 Ctrl+= / Ctrl+- / Ctrl+0 同样有效。文字和间距一起变，不是只放大字号。</p>';
  }

  function offText(v) {
    return (v > 0 ? '+' : '') + v + ' ms';
  }

  /* ---- 歌词：全屏居中 / 卡拉OK / 长音动画 / 偏移校准 / 行颜色 ---- */
  function lyricRows() {
    var colors = [
      ['auto', '跟随强调色'], ['white', '白'], ['pink', '粉'], ['orange', '橙'], ['yellow', '黄'],
      ['green', '绿'], ['cyan', '青'], ['blue', '蓝'], ['purple', '紫'], ['magenta', '品红'], ['rainbow', '彩虹']
    ];
    var dots = colors.map(function (c) {
      var name = c[0], label = c[1];
      var bg = name === 'rainbow'
        ? 'conic-gradient(from 0deg,#ff8fb1,#ffd36b,#8ce5a7,#7fe2df,#93b9ff,#c7a4ff,#ff8fb1)'
        : (name === 'auto' ? 'color-mix(in srgb, var(--accent) 80%, #ffffff)' : LCOLORS[name]);
      return '<button class="lcol' + (s.lyrColor === name ? ' is-on' : '') + '" title="' + label +
        '" data-act="exp:lyrColor:' + name + '" style="background:' + bg + '"></button>';
    }).join('');

    var off = window.DMLyricOff.values();
    var trackShown = off.hasTrack ? off.track : off.global;

    return '' +
      swRow('exp:center', s.lyrCenter, '全屏歌词居中', '沉浸式视图里的同步歌词行居中排，不跟首页那条对齐设置走') +
      swRow('exp:karaoke', s.karaoke, '逐字高亮',
        '只认真实字级时间戳：有就按字点亮，没有就整句，绝不按行宽平均扫' +
        (function () {
          try {
            if (typeof window.DMLyricHasWord === 'function')
              return window.DMLyricHasWord() ? '；本曲有字级时间戳' : '；本曲只有整句时间戳，已按整句显示';
          } catch (e) { }
          return '';
        })()) +
      swRow('exp:longnote', s.longNote, '长音动画', '超过 4 秒的行会走得更慢，并加一层呼吸光') +
      '<div class="srow srow--top"><span>歌词整体偏移</span>' +
        '<div class="stepper">' +
          '<button class="stepper__btn" data-act="exp:lyricOff:g:-" aria-label="减少">−</button>' +
          '<span class="stepper__val tnum">' + offText(off.global) + '</span>' +
          '<button class="stepper__btn" data-act="exp:lyricOff:g:+" aria-label="增加">+</button>' +
        '</div></div>' +
      '<p class="snote">正数歌词延后、负数提前，所有歌生效，范围 ±500ms。</p>' +
      '<div class="srow"><span>本歌偏移</span>' +
        '<div class="stepper">' +
          '<button class="stepper__btn" data-act="exp:lyricOff:t:-" aria-label="减少">−</button>' +
          '<span class="stepper__val tnum">' + offText(trackShown) + '</span>' +
          '<button class="stepper__btn" data-act="exp:lyricOff:t:+" aria-label="增加">+</button>' +
        '</div></div>' +
      '<p class="snote">只覆盖当前这首歌，是绝对值；未单独调时显示的是整体偏移。</p>' +
      '<div class="swrow"><div class="swrow__txt"><b>本歌恢复默认</b>' +
        '<span>删掉这首歌的单独偏移，回到整体值</span></div>' +
        '<button class="btn btn--ghost" data-act="exp:lyricOff:reset">恢复</button></div>' +
      '<div class="swrow swrow--col"><div class="swrow__txt"><b>正在演唱的歌词行颜色</b>' +
        '<span>首页那几行和全屏歌词都算；「跟随强调色」就是现在的配色逻辑</span></div>' +
        '<div class="lpicks">' + dots + '</div></div>';
  }

  /* ---- 播放：控件定制 + 点击封面 + 进度条特效 ---- */
  function playerRows() {
    var rows = CTL_KEYS.map(function (k) {
      return swRow('exp:ctl:' + k, !!s.ctl[k], CTL_LABEL[k][0], CTL_LABEL[k][1]);
    }).join('');

    var seekOpts = [['none', '无'], ['wave', '蛇形波浪'], ['shake', '完全抖动'], ['flow', '色彩流动'], ['glow', '辉光呼吸'], ['flowshake', '流动 + 抖动']];
    return '' +
      '<p class="snote">下面这些只影响播放栏显示什么，功能本身都还在。预览会实时更新。</p>' +
      '<div class="fxprev-wrap"><span class="fxprev__label">预览</span>' + previewStrip() + '</div>' +
      '<div class="swlist">' + rows + '</div>' +

      '<div class="srow srow--top"><span>进度条特效</span>' +
        '<div class="seg seg--wrap">' + seekOpts.map(function (o) {
          return segAct('exp:seek', o[0], o[1], s.seek === o[0]);
        }).join('') + '</div></div>' +
      '<p class="snote">作用在播放栏那条已播放的进度上，也同步到沉浸式视图。<b>蛇形波浪</b>只把已播放的那一段变成一串高频小波浪，' +
        '浪头是圆点加光晕，播放时波浪自己往前游；还没播到的部分是直的；暂停时整条会自己摊平成一条直线，继续播放再缓缓起浪。' +
        '<b>完全抖动</b>是整条轻微高频抖，' +
        '<b>色彩流动</b>是一段色带在条内往前跑，<b>辉光呼吸</b>是外发光慢慢涨落；全屏播放或长时间听建议选前两个之一，抖动更"带感"。</p>' +

      swRow('exp:rainbow', !!s.waveRainbow, '蛇形波浪七彩流光',
        '已播放的那段波浪变成一条往前流的彩虹，浪头圆点跟着变色；关掉就回到跟随强调色的纯色。只在上面选了「蛇形波浪」时才有') +

      '<div class="swrow swrow--col"><div class="swrow__txt"><b>点击封面时</b>' +
        '<span>点播放栏左边那块封面（播放栏左侧整块区域）会发生什么</span></div>' +
        '<div class="picks">' +
          pickRow('cover', 'immersive', '打开沉浸式视图', '展开全屏播放界面，封面放大', s.cover === 'immersive') +
          pickRow('cover', 'info', '显示音频信息面板', '弹出采样率、位深度、输出格式那张小卡', s.cover === 'info') +
          pickRow('cover', 'none', '不执行任何操作', '完全禁用点击——适合误触多的用户', s.cover === 'none') +
        '</div></div>';
  }

  /* ---- 音乐库：启动扫描 / 忽略冠词 / 重新扫描 / 检测重复 ---- */
  function libraryRows() {
    return '' +
      '<div class="swrow"><div class="swrow__txt"><b>启动时扫描</b>' +
        '<span>开着时启动会重新扫一遍音乐库；关掉就直接用上次的曲库，启动更快</span></div>' +
        '<button class="sw" role="switch" aria-checked="' + (window.__prefs && window.__prefs.scanOnStart === false ? 'false' : 'true') +
        '" data-act="exp:scanOnStart"><i></i></button></div>' +
      '<div class="swrow"><div class="swrow__txt"><b>排序时忽略冠词</b>' +
        '<span>The / A / An / 这 / 那 不参与首字母排序</span></div>' +
        '<button class="sw" role="switch" aria-checked="' + (s.ignoreArt ? 'true' : 'false') +
        '" data-act="exp:ignoreArt"><i></i></button></div>' +
      '<div class="swrow"><div class="swrow__txt"><b>重新扫描音乐库</b>' +
        '<span>把已知文件夹重扫一遍，新丢进去的文件会补进来</span></div>' +
        '<button class="btn btn--ghost" data-act="rescan">重新扫描</button></div>' +
      '<div class="swrow"><div class="swrow__txt"><b>检测重复文件</b>' +
        '<span>按文件大小 + 内容指纹找同一首歌的多份拷贝</span></div>' +
        '<button class="btn btn--ghost" data-act="dupes">开始检测</button></div>' +
      '<div id="dupesBox" class="dupes" hidden></div>';
  }

  function rows(part) {
    if (part === 'appearance') return appearanceRows();
    if (part === 'lyric') return lyricRows();
    if (part === 'player') return playerRows();
    if (part === 'library') return libraryRows();
    return '';
  }

  /* ---------------- 交互 ---------------- */

  function set(key, val) {
    if (key === 'lyrcolor') key = 'lyrColor';
    if (key === 'contrast' || key === 'vfx' || key === 'perf' || key === 'seek' || key === 'cover' || key === 'lyrColor') {
      s[key] = val;
    } else if (key === 'scale') {
      if (val === '+' || val === '-') {
        var i = scaleSteps.indexOf(s.scale);
        if (i < 0) i = scaleSteps.indexOf(100);
        i = Math.max(0, Math.min(scaleSteps.length - 1, i + (val === '+' ? 1 : -1)));
        s.scale = scaleSteps[i];
      } else s.scale = Number(val) || 100;
    } else if (key === 'ctl') {
      s.ctl[val] = !s.ctl[val];
    } else if (key === 'center') s.lyrCenter = !s.lyrCenter;
    else if (key === 'karaoke') s.karaoke = !s.karaoke;
    else if (key === 'longnote') s.longNote = !s.longNote;
    else if (key === 'ignoreArt') s.ignoreArt = !s.ignoreArt;
    else if (key === 'lyricOff') {
      var lo = val.split(':');
      if (lo[0] === 'reset') window.DMLyricOff.resetTrack();
      else {
        var d = window.DMLyricOff.step * (lo[1] === '+' ? 1 : -1);
        if (lo[0] === 'g') window.DMLyricOff.addGlobal(d);
        else window.DMLyricOff.addTrack(d);
      }
      return;
    } else if (key === 'rainbow') s.waveRainbow = !s.waveRainbow;
    else if (key === 'scanOnStart') {
      var on = !(window.__prefs && window.__prefs.scanOnStart === false);
      try {
        if (window.chrome && chrome.webview) chrome.webview.postMessage({ cmd: 'prefs', patch: { scanOnStart: !!on } });
      } catch (e) {}
      return;
    }
    save();
    apply();
  }

  /* 排序用的键：开了「忽略冠词」就把开头的 The / A / An 摘掉 */
  var ARTICLES = /^(the|a|an|这|那|这些|那些)\s+/i;
  function sortKey(txt) {
    var t = String(txt || '').trim();
    if (!s.ignoreArt) return t.toLowerCase();
    return t.replace(ARTICLES, '').toLowerCase();
  }

  /* Ctrl+= / Ctrl+- / Ctrl+0 */
  document.addEventListener('keydown', function (e) {
    if (!(e.ctrlKey || e.metaKey)) return;
    if (e.key === '=' || e.key === '+') { e.preventDefault(); set('scale', '+'); refreshSettingsPage(); }
    else if (e.key === '-' || e.key === '_') { e.preventDefault(); set('scale', '-'); refreshSettingsPage(); }
    else if (e.key === '0') { e.preventDefault(); set('scale', '100'); refreshSettingsPage(); }
  });

  /* 快捷键改完缩放后，设置页上那个「100 %」得跟着改 */
  function refreshSettingsPage() {
    try {
      var v = document.querySelector('.stepper__val');
      if (v) v.textContent = s.scale + ' %';
    } catch (e) {}
  }

  /* 点封面：原来的点击处理在 app.js 里，这里只提供判定 */
  function coverAction() { return s.cover; }

  window.DMExp = {
    get: function () { return s; },
    rows: rows,
    set: set,
    apply: apply,
    applyCtl: applyCtl,
    sortKey: sortKey,
    coverAction: coverAction,
    seekFx: function () { return s.seek; },
    ignoreArt: function () { return s.ignoreArt; }
  };

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', apply);
  else apply();
})();