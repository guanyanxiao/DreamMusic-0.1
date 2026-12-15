/* 歌词来源分级：谁先有内容就用谁，顺序由用户在设置页拖出来。
   默认：内嵌歌词 → 逐字歌词(SPL) → LRC 文件 → 网络(第三方) → 自定义源。
   自定义源有两种写法，都在本机跑，不上传任何东西：
     1) 接口地址模板：填一个 URL，用 {title} {artist} {album} {dur} {path} 占位
     2) 脚本：%APPDATA%\DreamMusic\lyric-sources\*.js，暴露 search(ctx) 返回 LRC */
(function () {
  var KEY = 'dm.lyrsrc';

  var META = {
    embed: { name: '内嵌歌词', desc: '读歌曲文件自己的标签，不联网，最快' },
    spl: { name: 'SPL 逐字', desc: '逐字歌词缓存，能按字刷成扫光的那种' },
    lrc: { name: 'LRC 文件', desc: '歌曲旁边同名的 .lrc / .txt' },
    web: { name: '网络歌词', desc: '本地都没有时联网要一份，回来会存本，下次直接命中' },
    custom: { name: '自定义源', desc: '你自己填的接口或脚本，找不到会继续往下走' }
  };
  var DEFAULT_ORDER = ['embed', 'spl', 'lrc', 'web', 'custom'];

  var cfg = load();
  var scripts = [];
  var lastNeed = '';

  /* ---------- 配置 ---------- */
  function defaults() {
    return { order: DEFAULT_ORDER.slice(), on: { embed: true, spl: true, lrc: true, web: true, custom: false }, template: '', timeout: 6000 };
  }

  function load() {
    var d = defaults();
    try {
      var raw = localStorage.getItem(KEY);
      if (!raw) return d;
      var o = JSON.parse(raw) || {};
      if (Array.isArray(o.order)) {
        // 老版本把 SPL 和 LRC 合成了一级 file，这里就地拆开，不丢用户之前的排序
        var norm = [];
        o.order.forEach(function (id) {
          if (id === 'file') { norm.push('spl'); norm.push('lrc'); }
          else norm.push(id);
        });
        var seen = {};
        d.order = norm.filter(function (id) {
          var ok = META[id] && !seen[id];
          if (ok) seen[id] = 1;
          return ok;
        });
        DEFAULT_ORDER.forEach(function (id) { if (!seen[id]) d.order.push(id); });
      }
      if (o.on && typeof o.on === 'object') {
        Object.keys(d.on).forEach(function (k) {
          if (typeof o.on[k] === 'boolean') d.on[k] = o.on[k];
        });
        if (typeof o.on.spl !== 'boolean' && typeof o.on.file === 'boolean') d.on.spl = o.on.file;
        if (typeof o.on.lrc !== 'boolean' && typeof o.on.file === 'boolean') d.on.lrc = o.on.file;
      }
      if (typeof o.template === 'string') d.template = o.template;
      if (typeof o.timeout === 'number' && o.timeout >= 1000) d.timeout = Math.min(20000, o.timeout);
    } catch (e) {}
    return d;
  }

  function save() {
    try { localStorage.setItem(KEY, JSON.stringify(cfg)); } catch (e) {}
  }

  function activeOrder() {
    return cfg.order.filter(function (id) { return cfg.on[id]; });
  }

  function sync() {
    try {
      if (window.chrome && chrome.webview) {
        chrome.webview.postMessage({ cmd: 'lyric-order', order: activeOrder() });
      }
    } catch (e) {}
  }

  /* ---------- 设置页那一块 ---------- */
  function esc(s) {
    return String(s).replace(/[&<>"]/g, function (c) {
      return { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' }[c];
    });
  }

  var ICON_ON = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6"><path d="M2 12s3.6-6.5 10-6.5S22 12 22 12s-3.6 6.5-10 6.5S2 12 2 12Z"/><circle cx="12" cy="12" r="2.6"/></svg>';
  var ICON_OFF = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6"><path d="M3 3l18 18"/><path d="M10.6 6.1A10.9 10.9 0 0 1 12 6c6.4 0 10 6 10 6a17 17 0 0 1-3.3 3.8"/><path d="M6.4 7.9A17.6 17.6 0 0 0 2 12s3.6 6 10 6c1.4 0 2.7-.3 3.8-.8"/></svg>';

  function rowsHtml() {
    return cfg.order.map(function (id) {
      var m = META[id];
      var off = !cfg.on[id];
      return '<div class="railedit__row' + (off ? ' is-off' : '') + '" data-lid="' + id + '" draggable="true">' +
        '<span class="railedit__grip" aria-hidden="true"><i></i><i></i><i></i></span>' +
        '<span class="railedit__name"><b>' + esc(m.name) + '</b><i class="lrs__desc">' + esc(m.desc) + '</i></span>' +
        '<button class="railedit__eye" data-lreye="' + id + '" title="' + (off ? '启用这一级' : '停用这一级') + '">' + (off ? ICON_OFF : ICON_ON) + '</button>' +
        '</div>';
    }).join('');
  }

  function render() {
    return '' +
      '<section class="sgroup">' +
      '  <h2>歌词来源</h2>' +
      '  <p class="snote">播放器按这个顺序一级一级往下找，谁先拿到内容就用谁，后面的不再碰。按住一行拖动可以换顺序，右边的眼睛决定这一级开不开。改完立刻按新顺序重取当前这首。</p>' +
      '  <div class="railedit" id="lyrSrcEdit">' + rowsHtml() + '</div>' +
      '  <div class="srow"><span>当前顺序</span><span class="lrs__now" id="lrsNow">' + esc(activeOrder().map(function (id) { return META[id].name; }).join(' → ')) + '</span></div>' +
      '  <div class="srow"><span>改乱了</span><button class="btn btn--ghost" id="lrsReset">恢复默认顺序</button></div>' +

      '  <div class="ssub">自定义源</div>' +
      '  <p class="snote">这一级由你自己提供内容，播放器只负责在轮到时调用它。两种写法可以只填一种。</p>' +
      '  <div class="srow srow--stack"><span>接口地址模板</span>' +
      '    <input class="stext" id="lrsTpl" type="text" spellcheck="false" placeholder="https://你的服务/api/lrc?t={title}&a={artist}&d={dur}" value="' + esc(cfg.template) + '" />' +
      '  </div>' +
      '  <p class="snote">占位符：{title} {artist} {album} {dur} {path}，会做 URL 编码。返回纯 LRC 文本，或 JSON 里的 lrc / lyric / data / text 字段。</p>' +
      '  <div class="srow"><span>脚本目录</span>' +
      '    <button class="btn btn--ghost" id="lrsOpen">打开文件夹</button>' +
      '    <button class="btn btn--ghost" id="lrsReload">重新加载脚本</button>' +
      '    <span class="lrs__cnt" id="lrsCnt">' + scripts.length + ' 个脚本</span>' +
      '  </div>' +
      '  <p class="snote">目录里每个 .js 暴露一个 search(ctx)，可以 async；ctx 含 title/artist/album/durationMs/path。返回 LRC 字符串或 {lrc:"..."}。脚本在你自己的页面里跑，不联网也有上限，6 秒超时就跳过。</p>' +
      '</section>';
  }

  function paintNow() {
    var el = document.getElementById('lrsNow');
    if (el) el.textContent = activeOrder().map(function (id) { return META[id].name; }).join(' → ');
    var c = document.getElementById('lrsCnt');
    if (c) c.textContent = scripts.length + ' 个脚本';
  }

  function persist() {
    var box = document.getElementById('lyrSrcEdit');
    if (box) {
      var order = [].map.call(box.querySelectorAll('[data-lid]'), function (r) { return r.dataset.lid; });
      var on = {};
      [].forEach.call(box.querySelectorAll('[data-lid]'), function (r) { on[r.dataset.lid] = !r.classList.contains('is-off'); });
      cfg.order = order;
      cfg.on = on;
    }
    save();
    paintNow();
    sync();
  }

  /* ---------- 交互绑定 ---------- */
  function bind() {
    var box = document.getElementById('lyrSrcEdit');
    if (box && box.dataset.bound !== '1') {
      box.dataset.bound = '1';
      var dragId = null;
      var clearMarks = function () {
        [].forEach.call(box.querySelectorAll('[data-lid]'), function (r) { r.classList.remove('is-over-t', 'is-over-b'); });
      };

      box.addEventListener('click', function (e) {
        var eye = e.target.closest('[data-lreye]');
        if (!eye) return;
        var row = eye.closest('[data-lid]');
        row.classList.toggle('is-off');
        var off = row.classList.contains('is-off');
        eye.innerHTML = off ? ICON_OFF : ICON_ON;
        eye.title = off ? '启用这一级' : '停用这一级';
        persist();
      });

      box.addEventListener('dragstart', function (e) {
        var row = e.target.closest('[data-lid]');
        if (!row) return;
        dragId = row.dataset.lid;
        row.classList.add('is-drag');
        e.dataTransfer.effectAllowed = 'move';
        try { e.dataTransfer.setData('text/plain', dragId); } catch (err) {}
      });

      box.addEventListener('dragover', function (e) {
        if (!dragId) return;
        e.preventDefault();
        e.dataTransfer.dropEffect = 'move';
        var over = e.target.closest('[data-lid]');
        clearMarks();
        if (!over || over.dataset.lid === dragId) return;
        var r = over.getBoundingClientRect();
        over.classList.add(e.clientY > r.top + r.height / 2 ? 'is-over-b' : 'is-over-t');
      });

      box.addEventListener('drop', function (e) {
        if (!dragId) return;
        e.preventDefault();
        var dragging = box.querySelector('[data-lid="' + dragId + '"]');
        var over = e.target.closest('[data-lid]');
        clearMarks();
        if (!dragging || !over || over === dragging) return;
        var r = over.getBoundingClientRect();
        over.parentNode.insertBefore(dragging, e.clientY > r.top + r.height / 2 ? over.nextSibling : over);
        persist();
      });

      box.addEventListener('dragend', function () {
        dragId = null;
        clearMarks();
        [].forEach.call(box.querySelectorAll('[data-lid]'), function (r) { r.classList.remove('is-drag'); });
      });
    }

    var tpl = document.getElementById('lrsTpl');
    if (tpl && tpl.dataset.bound !== '1') {
      tpl.dataset.bound = '1';
      var commit = function () {
        cfg.template = tpl.value.trim();
        save();
      };
      tpl.addEventListener('change', commit);
      tpl.addEventListener('blur', commit);
    }

    var reset = document.getElementById('lrsReset');
    if (reset && reset.dataset.bound !== '1') {
      reset.dataset.bound = '1';
      reset.addEventListener('click', function () {
        cfg.order = DEFAULT_ORDER.slice();
        cfg.on = defaults().on;
        var box = document.getElementById('lyrSrcEdit');
        if (box) box.innerHTML = rowsHtml();
        persist();
      });
    }

    var open = document.getElementById('lrsOpen');
    if (open && open.dataset.bound !== '1') {
      open.dataset.bound = '1';
      open.addEventListener('click', function () { post({ cmd: 'lyric-src-open' }); });
    }

    var reload = document.getElementById('lrsReload');
    if (reload && reload.dataset.bound !== '1') {
      reload.dataset.bound = '1';
      reload.addEventListener('click', function () { post({ cmd: 'lyric-src-list' }); });
    }
  }

  /* ---------- 自定义源执行 ---------- */
  function post(msg) {
    try { if (window.chrome && chrome.webview) chrome.webview.postMessage(msg); } catch (e) {}
  }

  function fill(tpl, ctx) {
    return String(tpl).replace(/\{(title|artist|album|dur|path)\}/g, function (_, k) {
      var v = k === 'dur' ? ctx.durationMs : ctx[k];
      return encodeURIComponent(v == null ? '' : String(v));
    });
  }

  function withTimeout(p, ms) {
    return new Promise(function (resolve, reject) {
      var done = false;
      var t = setTimeout(function () { if (!done) { done = true; reject(new Error('timeout')); } }, ms);
      Promise.resolve(p).then(function (v) {
        if (done) return;
        done = true; clearTimeout(t); resolve(v);
      }, function (e) {
        if (done) return;
        done = true; clearTimeout(t); reject(e);
      });
    });
  }

  function pick(v) {
    if (v == null) return '';
    if (typeof v === 'string') {
      var s = v.trim();
      if (!s) return '';
      if (s.charAt(0) === '{' || s.charAt(0) === '[') {
        try { return pick(JSON.parse(s)); } catch (e) { return s; }
      }
      return s;
    }
    if (typeof v === 'object') {
      var keys = ['lrc', 'lyric', 'lyrics', 'data', 'text', 'content'];
      for (var i = 0; i < keys.length; i++) {
        var got = pick(v[keys[i]]);
        if (got) return got;
      }
    }
    return '';
  }

  function looksLikeLrc(t) {
    return /\[\d{1,2}:\d{1,2}[.:]\d{1,3}\]/.test(t);
  }

  function runScript(s, ctx) {
    var fn = new Function('ctx', 'api', '"use strict";\n' + s.code + '\n;return (typeof search === "function") ? search(ctx) : null;');
    return fn(ctx, { fetch: window.fetch ? window.fetch.bind(window) : null, post: post });
  }

  async function resolveCustom(ctx) {
    if (cfg.template) {
      try {
        var url = fill(cfg.template, ctx);
        var r = await withTimeout(fetch(url), cfg.timeout);
        if (r && r.ok) {
          var txt = pick(await r.text());
          if (looksLikeLrc(txt)) return { text: txt, name: '接口' };
        }
      } catch (e) {}
    }
    for (var i = 0; i < scripts.length; i++) {
      try {
        var res = await withTimeout(runScript(scripts[i], ctx), cfg.timeout);
        var lrc = pick(res);
        if (looksLikeLrc(lrc)) return { text: lrc, name: scripts[i].name };
      } catch (e) {}
    }
    return null;
  }

  /* ---------- 宿主消息 ---------- */
  function hookHost() {
    if (!(window.chrome && chrome.webview && chrome.webview.addEventListener)) return;
    chrome.webview.addEventListener('message', function (e) {
      var d = e.data;
      if (typeof d === 'string') { try { d = JSON.parse(d); } catch (err) { return; } }
      if (!d || typeof d !== 'object') return;

      if (d.type === 'lyric-src-list') {
        scripts = Array.isArray(d.items) ? d.items : [];
        paintNow();
        return;
      }

      if (d.type === 'lyric-need-custom') {
        var key = d.path + '|' + (d.title || '');
        if (key === lastNeed) return;
        lastNeed = key;
        var ctx = {
          title: d.title || '', artist: d.artist || '', album: d.album || '',
          durationMs: d.durationMs || 0, path: d.path || ''
        };
        resolveCustom(ctx).then(function (hit) {
          post({ cmd: 'lyric-custom', path: d.path, text: hit ? hit.text : '', name: hit ? hit.name : '' });
        }, function () {
          post({ cmd: 'lyric-custom', path: d.path, text: '', name: '' });
        });
      }
    });
  }

  function boot() {
    hookHost();
    bind();
    try { post({ cmd: 'lyric-src-list' }); } catch (e) {}
    /* 等页面把 ready 发完再同步，太早宿主的 webview 还没挂好 */
    setTimeout(sync, 1200);
    window.addEventListener('beforeunload', sync);
  }

  window.DMLyricSource = {
    render: render,
    bind: bind,
    sync: sync,
    state: function () {
      return { order: activeOrder(), template: cfg.template, scripts: scripts.map(function (s) { return s.name; }) };
    },
    test: function (title, artist) {
      return resolveCustom({ title: title || '', artist: artist || '', album: '', durationMs: 0, path: '' });
    }
  };

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot);
  else boot();
})();