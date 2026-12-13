/* =============================================================
   profiles.js —— 6 套外观 Profile 的配置、切换、参数面板
   一套 DOM + 两条渲染管线 + N 个能力开关。
   ============================================================= */
(function () {
  'use strict';

  var KEY = 'dm.profile';
  var KEY_BG = 'dm.profile.bg';
  var KEY_SCRIM = 'dm.profile.scrim';
  var KEY_BLUR = 'dm.profile.blur';
  var KEY_INK = 'dm.clear.ink';       /* 全透明档的字色：auto | white | black | theme */
  var KEY_WALL = 'dm.clear.wall';     /* 全透明档的壁纸开关：on | off */

  /* ------------------------------------------------------------
     能力开关：
       bgSource   solid | image | system | transparent
       panelBlur  on | off         普通面板是否允许毛玻璃
       floatBlur  on | off         浮层（播放条/抽屉/菜单）是否允许毛玻璃
       scrim      required | optional | none
       elevation  strong | medium | flat
     ------------------------------------------------------------ */
  var PROFILES = [
    {
      id: 'card', name: '悬浮卡片', pipe: 'B', cost: '低开销', desc: '纯色底，面板半透明加描边，卡片 hover 轻轻浮起来',
      bgSource: 'solid', panelBlur: 'off', floatBlur: 'off', scrim: 'none', elevation: 'strong'
    },
    {
      id: 'mica', name: '云母 Mica', pipe: 'A', cost: '低开销', desc: '系统材质打底，面板扁平只靠描边分层，不带任何上浮',
      bgSource: 'system', panelBlur: 'off', floatBlur: 'off', scrim: 'none', elevation: 'flat'
    },
    {
      id: 'translucent', name: '半透明', pipe: 'B', cost: '开销最低', desc: '面板纯 rgba 透明，全程不碰 backdrop-filter，最省性能',
      bgSource: 'solid', panelBlur: 'off', floatBlur: 'off', scrim: 'optional', elevation: 'medium'
    },
    {
      id: 'acrylic', name: '磨砂 Acrylic', pipe: 'B', cost: '中开销', desc: '普通面板半透明，只有播放条和抽屉吃 20px 模糊',
      bgSource: 'solid', panelBlur: 'off', floatBlur: 'on', scrim: 'none', elevation: 'medium'
    },
    {
      id: 'clear', name: '全透明', pipe: 'A', cost: '低开销', desc: '页面不放任何底色，桌面 100% 透出；靠描边和投影勾形状，字色可换白/黑/主题色',
      bgSource: 'transparent', panelBlur: 'off', floatBlur: 'off', scrim: 'optional', elevation: 'flat'
    },
    {
      /* 和「全透明」共用同一套玻璃外观，唯一区别是播放页那层径向暗纱也不铺。
         它不单独写一套 CSS，apply 时把 data-profile 仍写成 clear，只多挂一个 prof-void。 */
      id: 'void', name: '全透', pipe: 'A', cost: '低开销', desc: '连播放页那层极淡的暗纱也去掉，桌面完全裸露，一点颜色都不加',
      bgSource: 'transparent', panelBlur: 'off', floatBlur: 'off', scrim: 'none', elevation: 'flat'
    },
    {
      id: 'custom', name: '自定义背景图', pipe: 'B', cost: '中开销', desc: '自己的图铺满并整体模糊一次，加可调遮罩，浮层磨砂',
      bgSource: 'image', panelBlur: 'off', floatBlur: 'on', scrim: 'required', elevation: 'medium'
    }
  ];

  function byId(id) {
    for (var i = 0; i < PROFILES.length; i++) if (PROFILES[i].id === id) return PROFILES[i];
    return null;
  }

  function current() {
    /* 「全透」借 clear 的那套 CSS，data-profile 会是 clear，真实档位记在 data-profile-real */
    var id = document.body.getAttribute('data-profile-real') || document.body.getAttribute('data-profile') || 'card';
    return byId(id) || PROFILES[0];
  }

  function store(k, v) { try { localStorage.setItem(k, v); } catch (e) {} }
  function load(k) { try { return localStorage.getItem(k); } catch (e) { return null; } }

  /* ---------------- 应用 ---------------- */
  function apply(id, persist) {
    var p = byId(id) || PROFILES[0];
    /* 全透是全透明的无涂层版：CSS 全套走 clear，只多一个类把暗纱和环境光晕关掉 */
    var isVoid = p.id === 'void';
    document.body.setAttribute('data-profile', isVoid ? 'clear' : p.id);
    document.body.setAttribute('data-profile-real', p.id);
    document.body.classList.toggle('prof-void', isVoid);

    // 换外观会让 rail/播放条尺寸变化，浏览器可能顺手挪动滚动位置，先记下来
    var scrollers = [document.getElementById('pageHome'), document.getElementById('pageOther')];
    var kept = scrollers.map(function (s) { return s ? s.scrollTop : 0; });

    // 背景图只对 image 模式生效；其它模式一律摘掉，避免残留污染
    var bg = load(KEY_BG);
    var wallOn = load(KEY_WALL) !== 'off';
    var scrim = parseFloat(load(KEY_SCRIM));
    var blur = parseFloat(load(KEY_BLUR));

    if (isNaN(scrim)) scrim = p.id === 'custom' ? 0.28 : p.id === 'clear' ? 0.12 : 0.10;
    if (isNaN(blur)) blur = 30;

    var clearOn = p.bgSource === 'transparent';
    var clearWall = clearOn && wallOn && !!bg;

    if (p.bgSource === 'image' && bg) {
      document.documentElement.style.setProperty('--app-bg-image', 'url("' + bg + '")');
      /* 标记「用户自己的图已经在铺」：背景四态在 visuals.css 里让位，
         不然会被高特异性的渐变/纯色规则顶掉，导入的图永远看不见 */
      document.body.dataset.bgimg = '1';
      autoLight(bg);
    } else {
      // 没选图时不给图，交给 CSS 用主题色兜底（这样深浅主题都不会撞色）
      document.documentElement.style.removeProperty('--app-bg-image');
      delete document.body.dataset.bgimg;
    }

    /* 全透明档的壁纸是可选叠加：不给就是纯透明，给了才铺图 */
    if (clearWall) {
      document.documentElement.style.setProperty('--clear-wall', 'url("' + bg + '")');
    } else {
      document.documentElement.style.removeProperty('--clear-wall');
    }

    /* 字色：auto 跟主题，其余强制指定 */
    applyInk(load(KEY_INK) || 'auto');

    // 遮罩：required 不可关闭，optional 可调，none 归零
    // 全透明档没挂壁纸时必须是 0，一丁点压暗都会把桌面糊掉
    if (p.scrim === 'none' || (clearOn && !clearWall)) {
      document.documentElement.style.setProperty('--scrim-a', '0');
    } else {
      document.documentElement.style.setProperty('--scrim-a', String(scrim));
    }

    if (p.floatBlur === 'on' && p.id === 'custom') {
      document.documentElement.style.setProperty('--blur-amount', blur + 'px');
    }

    var hint = document.getElementById('titlebarHint');
    if (hint) hint.textContent = '本地音乐 · ' + p.name;

    // 真透明：把整个客户区交给 DWM，并且**不加任何材质**。
    // 用 mica/acrylic 的话系统会把桌面模糊成一片灰玻璃，看着就像"上面糊了层板"；
    // 用 none 又会把扩展撤掉、窗口变回实心。所以这里走专门的 glass 档。
    var backdrop = p.bgSource === 'transparent' ? 'glass'
                 : p.bgSource === 'system' ? 'mica'
                 : 'none';
    try { window.chrome?.webview?.postMessage({ cmd: 'backdrop', mode: backdrop }); } catch (e) {}

    // 一帧后再放回去，等重排结束
    requestAnimationFrame(function () {
      scrollers.forEach(function (s, i) { if (s && kept[i] !== undefined) s.scrollTop = kept[i]; });
    });

    if (persist !== false) store(KEY, p.id);
  }

  /* 全透明档的字色：auto 跟主题、white 白、black 黑、theme 主题色。
     同时把文字投影的色调反过来 —— 白字配黑影，黑字配白影，不然贴同色壁纸会糊成一团。 */
  function applyInk(v) {
    var b = document.body.style;
    b.removeProperty('--clear-ink');
    b.setProperty('--clear-shadow-tint', 'rgb(0 0 0 / .58)');
    if (v === 'white') {
      b.setProperty('--clear-ink', '#ffffff');
    } else if (v === 'black') {
      b.setProperty('--clear-ink', '#0b0c0f');
      b.setProperty('--clear-shadow-tint', 'rgb(255 255 255 / .55)');
    } else if (v === 'theme') {
      b.setProperty('--clear-ink', 'var(--theme-accent, var(--accent))');
    } else if (v === 'cover') {
      /* 跟随专辑封面：颜色由 app.js 从封面上取，挂在 --cover-accent 上；
         取不到（没封面）就退回主题色，不至于整页没字 */
      b.setProperty('--clear-ink', 'var(--cover-accent, var(--accent))');
    }
  }

  /* 背景图亮就自动切浅色文字方案，暗就深色 —— 只在 custom 下生效 */
  function autoLight(dataUrl) {
    try {
      var img = new Image();
      img.onload = function () {
        var c = document.createElement('canvas');
        c.width = c.height = 32;
        var g = c.getContext('2d');
        g.drawImage(img, 0, 0, 32, 32);
        var d = g.getImageData(0, 0, 32, 32).data;
        var sum = 0;
        for (var i = 0; i < d.length; i += 4) {
          sum += 0.2126 * d[i] + 0.7152 * d[i + 1] + 0.0722 * d[i + 2];
        }
        var lum = sum / (d.length / 4) / 255;
        if (window.DMTheme && typeof window.DMTheme.followMode === 'function') {
          window.DMTheme.followMode(lum > 0.58);
        }
      };
      img.src = dataUrl;
    } catch (e) {}
  }

  /* ---------------- 渲染设置页 ----------------
     app.js 的 viewSettings() 里调用 DMProfile.render() 取得 HTML
     ------------------------------------------------------------ */
  function render() {
    var p = current();
    var bg = load(KEY_BG);
    var scrim = parseFloat(load(KEY_SCRIM));
    var blur = parseFloat(load(KEY_BLUR));
    if (isNaN(scrim)) scrim = p.id === 'custom' ? 0.28 : p.bgSource === 'transparent' ? 0.55 : 0.10;
    if (isNaN(blur)) blur = 30;

    var cards = PROFILES.map(function (x) {
      return (
        '<button class="profile-card' + (x.id === p.id ? ' is-on' : '') + '" data-p="' + x.id + '" data-profile-set="' + x.id + '">' +
        '<span class="profile-card__top">' +
        '<span class="profile-card__name">' + x.name + '</span>' +
        '<span class="profile-card__pipe" title="' + (x.pipe === 'A' ? '系统材质绘制' : '应用内自绘') + '">' + (x.cost || '低开销') + '</span>' +
        '</span>' +
        '<span class="profile-card__swatch"></span>' +
        '<span class="snote">' + x.desc + '</span>' +
        '</button>'
      );
    }).join('');

    /* 参数区：按能力开关决定显示什么，不是拿 opacity 糊弄 */
    var opts = [];
    var ink = load(KEY_INK) || 'auto';
    var wallOn = load(KEY_WALL) !== 'off';

    if (p.bgSource === 'transparent') {
      var inkOpts = [
        ['auto', '自动'], ['white', '白'], ['black', '黑'], ['theme', '主题色'], ['cover', '跟随封面']
      ].map(function (x) {
        return '<button class="ink-chip' + (ink === x[0] ? ' is-on' : '') + '" data-ink="' + x[0] + '">' + x[1] + '</button>';
      }).join('');
      opts.push('<div class="srow"><span>字色</span><div class="inkpick">' + inkOpts + '</div></div>');
      opts.push(
        '<div class="srow"><span>壁纸</span>' +
        '<div class="bg-thumb" id="bgPick" style="' + (bg ? 'background-image:url(\'' + bg + '\')' : '') + '">' +
        (bg ? '点击更换' : '点一下选张图（jpg / png）') +
        '</div></div>'
      );
      opts.push(
        '<div class="srow"><span>壁纸叠加</span><div class="inkpick">' +
        '<button class="ink-chip' + (wallOn && bg ? ' is-on' : '') + '" data-wall="on">开启</button>' +
        '<button class="ink-chip' + (!wallOn || !bg ? ' is-on' : '') + '" data-wall="off">关闭（纯透明）</button>' +
        '</div></div>'
      );
      if (bg && wallOn) {
        opts.push(
          '<div class="srow"><span>遮罩暗度</span>' +
          '<input type="range" min="0" max="80" value="' + Math.round(scrim * 100) + '" class="srange" id="scrimRange" /></div>'
        );
      }
      opts.push('<p class="snote">不挂壁纸时窗口就是一块玻璃：桌面原样透出，只剩描边、投影和文字。字色建议按壁纸深浅挑一个，别跟桌面同色。</p>');
    } else if (p.bgSource === 'image') {
      opts.push(
        '<div class="srow"><span>背景图</span>' +
        '<div class="bg-thumb" id="bgPick" style="' + (bg ? 'background-image:url(\'' + bg + '\')' : '') + '">' +
        (bg ? '点击更换' : '点击选择图片（jpg / png）') +
        '</div></div>' +
        '<div class="srow"><span>遮罩暗度</span>' +
        '<input type="range" min="0" max="80" value="' + Math.round(scrim * 100) + '" class="srange" id="scrimRange" /></div>' +
        '<div class="srow"><span>背景模糊</span>' +
        '<input type="range" min="0" max="60" value="' + Math.round(blur) + '" class="srange" id="blurRange" /></div>'
      );
    } else if (p.scrim === 'none') {
      opts.push('<p class="snote">当前模式由系统/纯色打底，不需要遮罩，也没有背景图入口。</p>');
    } else {
      opts.push(
        '<div class="srow"><span>遮罩暗度</span>' +
        '<input type="range" min="0" max="80" value="' + Math.round(scrim * 100) + '" class="srange" id="scrimRange" /></div>'
      );
    }

    if (p.bgSource === 'system') {
      opts.push('<p class="snote snote--warn">当前模式不支持自定义背景图。</p>');
    }
    if (p.floatBlur === 'off' && p.bgSource !== 'transparent') {
      opts.push('<p class="snote">当前模式不启用浮层模糊，播放条和抽屉都是实色。</p>');
    }

    return (
      '<div class="profile-grid">' + cards + '</div>' +
      '<div class="appearance-opts" id="appearanceOpts">' + opts.join('') + '</div>' +
      '<input type="file" id="bgFile" accept="image/*" hidden />'
    );
  }

  /* ---------------- 事件 ---------------- */
  function bind() {
    document.addEventListener('click', function (e) {
      var t = e.target.closest ? e.target.closest('[data-profile-set]') : null;
      if (t) {
        e.preventDefault();
        apply(t.getAttribute('data-profile-set'));
        repaint();
        return;
      }

      var pick = e.target.closest ? e.target.closest('#bgPick') : null;
      if (pick) {
        var f = document.getElementById('bgFile');
        if (f) f.click();
        return;
      }

      var inkBtn = e.target.closest ? e.target.closest('[data-ink]') : null;
      if (inkBtn) {
        e.preventDefault();
        store(KEY_INK, inkBtn.getAttribute('data-ink'));
        applyInk(inkBtn.getAttribute('data-ink'));
        repaint();
        return;
      }

      var wallBtn = e.target.closest ? e.target.closest('[data-wall]') : null;
      if (wallBtn) {
        e.preventDefault();
        store(KEY_WALL, wallBtn.getAttribute('data-wall'));
        apply(current().id);
        repaint();
        return;
      }
    });

    document.addEventListener('change', function (e) {
      if (e.target && e.target.id === 'bgFile') {
        var file = e.target.files && e.target.files[0];
        if (!file) return;
        var reader = new FileReader();
        reader.onload = function () {
          var url = String(reader.result);
          // 大图压一下，localStorage 只有 5MB 左右
          shrink(url, function (small) {
            store(KEY_BG, small);
            store(KEY_WALL, 'on');
            apply(current().id);
            repaint();
          });
        };
        reader.readAsDataURL(file);
        return;
      }

      if (e.target && e.target.id === 'scrimRange') {
        store(KEY_SCRIM, String(Number(e.target.value) / 100));
        apply(current().id);
      }
      if (e.target && e.target.id === 'blurRange') {
        store(KEY_BLUR, String(Number(e.target.value)));
        apply(current().id);
      }
    });

    document.addEventListener('input', function (e) {
      if (e.target && e.target.id === 'scrimRange') {
        document.documentElement.style.setProperty('--scrim-a', String(Number(e.target.value) / 100));
      }
      if (e.target && e.target.id === 'blurRange') {
        document.documentElement.style.setProperty('--blur-amount', Number(e.target.value) + 'px');
      }
    });
  }

  /* 长边压到 1920，质量 0.82 —— 够铺满 1600 宽的窗口，又不至于撑爆存储 */
  function shrink(dataUrl, done) {
    try {
      var img = new Image();
      img.onload = function () {
        var max = 1920;
        var w = img.width, h = img.height;
        var k = Math.min(1, max / Math.max(w, h));
        var c = document.createElement('canvas');
        c.width = Math.round(w * k);
        c.height = Math.round(h * k);
        c.getContext('2d').drawImage(img, 0, 0, c.width, c.height);
        done(c.toDataURL('image/jpeg', 0.82));
      };
      img.onerror = function () { done(dataUrl); };
      img.src = dataUrl;
    } catch (e) { done(dataUrl); }
  }

  /* 设置页是重绘出来的，改完外观要让它重画一遍 */
  function repaint() {
    var root = document.getElementById('viewRoot');
    if (!root) return;
    var btn = document.querySelector('.tile[data-view="settings"].is-active');
    if (!btn) return;
    if (typeof window.DMRepaintSettings === 'function') window.DMRepaintSettings();
  }

  window.DMProfile = {
    list: PROFILES,
    current: current,
    apply: apply,
    render: render
  };

  bind();
  apply(load(KEY) || 'card', false);
})();
