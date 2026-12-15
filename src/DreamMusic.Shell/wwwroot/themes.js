/* ==================================================================
   梦之音乐 · 主题选择器（themes.js）
   ------------------------------------------------------------------
   26 套主题，浅色 12 / 深色 14，色相与明暗一并定义在 themes.css。
   这个文件只做三件事：
     1) 把 id 写到 <body data-theme>，并把明暗类切对；
     2) 记住用户选择（localStorage）；
     3) 渲染设置页里那排色卡。

   设计约束：主题必须能跟皮肤自由组合，所以这里绝不碰 data-skin，
   也不碰任何形状/间距相关的 token。
   ================================================================== */
(function () {
  'use strict';

  var KEY = 'dm.theme';

  // 这里只留语义：id / 名称 / 明暗。所有颜色（含色卡小样的底色）
  // 都由 themes.css 里 accnet 的推导规则现算，不在 JS 里存任何色值。
  var THEMES = [
    // ── 浅色 ──
    { id: 'default', name: '翡翠', tag: '浅色', mode: 'light' },
    { id: 'midnight-light', name: '子夜', tag: '浅色', mode: 'light' },
    { id: 'sunset-light', name: '日落', tag: '浅色', mode: 'light' },
    { id: 'lavender-light', name: '薰衣草', tag: '浅色', mode: 'light' },
    { id: 'crimson-light', name: '绯红', tag: '浅色', mode: 'light' },
    { id: 'ocean-light', name: '海洋', tag: '浅色', mode: 'light' },
    { id: 'forest-light', name: '森林', tag: '浅色', mode: 'light' },
    { id: 'rose-light', name: '玫瑰', tag: '浅色', mode: 'light' },
    { id: 'aurora-light', name: '极光', tag: '浅色', mode: 'light' },
    { id: 'mocha-light', name: '摩卡', tag: '浅色', mode: 'light' },
    { id: 'graphite-light', name: '石墨', tag: '浅色', mode: 'light' },
    { id: 'nordic-light', name: '北欧', tag: '浅色', mode: 'light' },
    // ── 深色 ──
    { id: 'default-dark', name: '翡翠', tag: '深色', mode: 'dark' },
    { id: 'oled', name: '纯黑', tag: '深色', mode: 'dark' },
    { id: 'midnight', name: '子夜', tag: '深色', mode: 'dark' },
    { id: 'sunset', name: '日落', tag: '深色', mode: 'dark' },
    { id: 'lavender', name: '薰衣草', tag: '深色', mode: 'dark' },
    { id: 'crimson', name: '绯红', tag: '深色', mode: 'dark' },
    { id: 'ocean', name: '海洋', tag: '深色', mode: 'dark' },
    { id: 'neon', name: '霓虹', tag: '深色', mode: 'dark' },
    { id: 'forest', name: '森林', tag: '深色', mode: 'dark' },
    { id: 'rose', name: '玫瑰', tag: '深色', mode: 'dark' },
    { id: 'aurora', name: '极光', tag: '深色', mode: 'dark' },
    { id: 'mocha', name: '摩卡', tag: '深色', mode: 'dark' },
    { id: 'graphite', name: '石墨', tag: '深色', mode: 'dark' },
    { id: 'nordic', name: '北欧', tag: '深色', mode: 'dark' }
  ];

  // 明暗成对关系（对齐原版 sun/moon 的对翻逻辑）
  var PAIR = {
    'default': 'default-dark', 'default-dark': 'default',
    'midnight-light': 'midnight', 'midnight': 'midnight-light',
    'sunset-light': 'sunset', 'sunset': 'sunset-light',
    'lavender-light': 'lavender', 'lavender': 'lavender-light',
    'crimson-light': 'crimson', 'crimson': 'crimson-light',
    'ocean-light': 'ocean', 'ocean': 'ocean-light',
    'forest-light': 'forest', 'forest': 'forest-light',
    'rose-light': 'rose', 'rose': 'rose-light',
    'aurora-light': 'aurora', 'aurora': 'aurora-light',
    'mocha-light': 'mocha', 'mocha': 'mocha-light',
    'graphite-light': 'graphite', 'graphite': 'graphite-light',
    'nordic-light': 'nordic', 'nordic': 'nordic-light'
  };

  var DEFAULT_ID = 'default-dark';
  var current = DEFAULT_ID;

  function byId(id) {
    for (var i = 0; i < THEMES.length; i++) if (THEMES[i].id === id) return THEMES[i];
    return null;
  }

  function apply(id, persist) {
    var t = byId(id) || byId(DEFAULT_ID);
    current = t.id;
    document.body.dataset.theme = t.id;
    // 明暗跟着主题走，保证 body.light 与主题色一致
    document.body.classList.toggle('light', t.mode === 'light');
    if (persist !== false) {
      try { localStorage.setItem(KEY, t.id); localStorage.setItem('dm.light', t.mode === 'light' ? '1' : '0'); } catch (e) {}
    }
    // 波形用的是 --accent，换主题后要重画一遍才不变色
    try {
      if (typeof applyCoverAccent === 'function') applyCoverAccent();
    } catch (e) {}
    try {
      if (typeof drawWave === 'function') drawWave();
      if (typeof drawNpWave === 'function') drawNpWave();
    } catch (e) {}
    syncCards();
    /* 通知视觉层（配色预设要让位，否则两套色打架）；用 try 兜住旧缓存 */
    try {
      document.dispatchEvent(new CustomEvent('dm:theme', { detail: { id: t.id, mode: t.mode } }));
    } catch (e) {}
  }

  /** 顶栏太阳/月亮或设置页深浅段位：切到同色系的另一明暗档。
      不管主题明暗本来对不对，都走一遍 apply —— 明暗类的唯一来源就是主题层，
      而且必须广播 dm:theme，让配色预设让位；早退会留下「深色骨架 + 浅色预设」的半截状态。 */
  function followMode(onLight) {
    var t = byId(current);
    var next;
    if (!t) next = onLight ? 'default' : 'default-dark';
    else if ((t.mode === 'light') === !!onLight) next = t.id;
    // oled / neon 没有浅色对应，退回默认档
    else next = PAIR[t.id] || (onLight ? 'default' : 'default-dark');
    apply(next, true);
  }

  function syncCards() {
    var nodes = document.querySelectorAll('.theme-card');
    for (var i = 0; i < nodes.length; i++) {
      nodes[i].classList.toggle('is-on', nodes[i].dataset.themeId === current);
    }
  }

  /** 设置页里那排色卡 */
  function render() {
    var cards = THEMES.map(function (t) {
      var on = t.id === current ? ' is-on' : '';
      /* 深浅只是说明，不是按钮：太阳=浅色、月亮=深色，路径与顶栏那颗切换键同一套 */
      var tagIco = t.mode === 'light'
        ? '<svg viewBox="0 0 24 24"><circle cx="12" cy="12" r="4"/><path d="M12 3v2M12 19v2M3 12h2M19 12h2M5.6 5.6l1.4 1.4M17 17l1.4 1.4M18.4 5.6 17 7M7 17l-1.4 1.4"/></svg>'
        : '<svg viewBox="0 0 24 24"><path d="M15 4a7 7 0 1 0 4 12.6A8 8 0 0 1 15 4z"/></svg>';
      return '<button class="theme-card' + on + '" data-act="theme-set:' + t.id + '" data-theme-id="' + t.id + '">' +
        '<span class="theme-card__sw"></span>' +
        '<span class="theme-card__name">' + t.name + '</span>' +
        '<span class="theme-card__tag" title="' + t.tag + '" aria-hidden="true">' + tagIco + '</span>' +
        '</button>';
    }).join('');
    return '<div class="theme-grid">' + cards + '</div>';
  }

  // 启动：恢复上次选择
  try {
    var saved = localStorage.getItem(KEY);
    if (saved && byId(saved)) apply(saved, false);
    else apply(document.body.classList.contains('light') ? 'default' : DEFAULT_ID, false);
  } catch (e) {
    apply(DEFAULT_ID, false);
  }

  window.DMTheme = {
    list: THEMES,
    apply: apply,
    followMode: followMode,
    render: render,
    get current() { return current; }
  };
})();