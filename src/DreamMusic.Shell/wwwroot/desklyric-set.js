/* 桌面歌词设置：读当前样式 → 控件双向绑定 → 每改一项立刻 invoke('lyric_style', {value:补丁}) */
(function () {
  'use strict';

  var $ = function (s) { return document.querySelector(s); };
  function invoke(cmd, args) {
    var c = window.__TAURI__ && window.__TAURI__.core;
    return c ? c.invoke(cmd, args || {}) : Promise.reject(new Error('no tauri'));
  }

  /* 和 Rust 侧 Style::default() 完全一致 */
  var DEFAULTS = {
    fontFamily: 'Microsoft YaHei UI', fontSize: 30, bold: true, italic: false,
    lineCount: 2, twoLineLayout: 'next',
    colorPast: '#FFFFFF8C', colorCurrent: '#FFFFFFFF', colorFuture: '#FFFFFF9E',
    colorWordSung: '#FFFFFFFF', colorWordUnsung: '#FFFFFF9E',
    opacity: 0.96, locked: false, vertical: false, widthRatio: 0.5,
    showTranslation: true, wordHighlight: true,
    strokeWidth: 2.6, colorStroke: '#000000CC',
    barAutoHide: true, showBackdrop: true
  };

  var FAMILIES = [
    'Microsoft YaHei UI', 'Microsoft YaHei', '微软雅黑', '等线', 'SimHei', 'SimSun',
    'KaiTi', 'FangSong', 'STXihei', 'STKaiti', 'DengXian', 'Segoe UI', 'Arial',
    'Georgia', 'Consolas', 'Times New Roman'
  ];

  var st = null;

  function hexParts(c) {
    var v = (c || '').replace('#', '');
    if (v.length === 8) return { rgb: '#' + v.slice(0, 6), a: parseInt(v.slice(6, 8), 16) / 255 };
    if (v.length === 6) return { rgb: '#' + v, a: 1 };
    return { rgb: '#ffffff', a: 1 };
  }
  function joinHex(rgb, a) {
    var al = Math.round(Math.max(0, Math.min(1, a)) * 255).toString(16).toUpperCase();
    return (rgb + (al.length < 2 ? '0' + al : al)).toUpperCase();
  }

  /* 色块照 C# Swatch()：底是面板色，里面一个 14px 色点（按真实 alpha 叠上去）+ 百分比 */
  function paintSwatch(btn, hex) {
    var p = hexParts(hex);
    var rgba = 'rgba(' +
      parseInt(p.rgb.slice(1, 3), 16) + ',' +
      parseInt(p.rgb.slice(3, 5), 16) + ',' +
      parseInt(p.rgb.slice(5, 7), 16) + ',' + p.a.toFixed(2) + ')';
    var dot = btn.querySelector('.pdot');
    if (dot) dot.style.background = rgba;
    var pct = btn.querySelector('.pct');
    if (pct) pct.textContent = Math.round(p.a * 100) + '%';
    var inp = btn.querySelector('input');
    if (inp) inp.value = p.rgb;
  }

  var pending = null;
  var flushTimer = 0;

  function flush() {
    if (flushTimer) {
      clearTimeout(flushTimer);
      flushTimer = 0;
    }
    if (!pending) return Promise.resolve();
    var patch = pending;
    pending = null;
    return invoke('lyric_style', { value: patch }).catch(function () { });
  }

  function apply(patch) {
    Object.assign(st, patch);
    /* 滑块连续 input 合并成短窗口一次 invoke，避免每条事件同步落盘/重排 */
    pending = Object.assign(pending || {}, patch);
    if (!flushTimer) flushTimer = setTimeout(flush, 30);
  }

  function sync() {
    $('#rSize').value = st.fontSize;
    $('#vSize').textContent = Math.round(st.fontSize) + ' px';
    $('#selFamily').value = st.fontFamily;
    $('#cbBold').checked = !!st.bold;
    $('#cbItalic').checked = !!st.italic;
    $('#rdOne').checked = (st.lineCount || 2) <= 1;
    $('#rdTwo').checked = (st.lineCount || 2) >= 2;
    $('#selLayout').value = st.twoLineLayout === 'prev' ? 'prev' : 'next';
    paintSwatch($('#cPast'), st.colorPast);
    paintSwatch($('#cCurrent'), st.colorCurrent);
    paintSwatch($('#cFuture'), st.colorFuture);
    paintSwatch($('#cWordSung'), st.colorWordSung);
    paintSwatch($('#cWordUnsung'), st.colorWordUnsung);
    $('#rOp').value = Math.round((st.opacity == null ? 0.96 : st.opacity) * 100);
    $('#vOp').textContent = Math.round((st.opacity == null ? 0.96 : st.opacity) * 100) + '%';
    $('#rStroke').value = Math.round((st.strokeWidth || 0) * 10);
    $('#vStroke').textContent = (st.strokeWidth || 0).toFixed(1);
    $('#cbVertical').checked = !!st.vertical;
    $('#cbTr').checked = st.showTranslation !== false;
    $('#cbBackdrop').checked = st.showBackdrop !== false;
    $('#cbWord').checked = st.wordHighlight !== false;
  }

  function bind() {
    $('#rSize').addEventListener('input', function () {
      $('#vSize').textContent = this.value + ' px';
      apply({ fontSize: Number(this.value) });
    });
    $('#selFamily').addEventListener('change', function () { apply({ fontFamily: this.value }); });
    $('#cbBold').addEventListener('change', function () { apply({ bold: this.checked }); });
    $('#cbItalic').addEventListener('change', function () { apply({ italic: this.checked }); });
    $('#rdOne').addEventListener('change', function () { if (this.checked) apply({ lineCount: 1 }); });
    $('#rdTwo').addEventListener('change', function () { if (this.checked) apply({ lineCount: 2 }); });
    $('#selLayout').addEventListener('change', function () { apply({ twoLineLayout: this.value }); });

    document.querySelectorAll('.color input').forEach(function (inp) {
      inp.addEventListener('input', function () {
        var k = this.getAttribute('data-k');
        var old = hexParts(st[k]);
        var hex = joinHex(this.value, old.a);
        st[k] = hex;
        paintSwatch(this.parentNode, hex);
        apply({ [k]: hex });
      });
    });

    $('#rOp').addEventListener('input', function () {
      $('#vOp').textContent = this.value + '%';
      apply({ opacity: Number(this.value) / 100 });
    });
    $('#rStroke').addEventListener('input', function () {
      var v = Number(this.value) / 10;
      $('#vStroke').textContent = v.toFixed(1);
      apply({ strokeWidth: v });
    });
    $('#cbVertical').addEventListener('change', function () { apply({ vertical: this.checked }); });
    $('#cbTr').addEventListener('change', function () { apply({ showTranslation: this.checked }); });
    $('#cbBackdrop').addEventListener('change', function () { apply({ showBackdrop: this.checked }); });
    $('#cbWord').addEventListener('change', function () { apply({ wordHighlight: this.checked }); });

    $('#btnReset').addEventListener('click', function () {
      if (flushTimer) { clearTimeout(flushTimer); flushTimer = 0; }
      pending = null;
      invoke('lyric_style', { value: DEFAULTS }).then(function (next) {
        st = next; sync();
      }).catch(function () { });
    });
    $('#btnDone').addEventListener('click', function () {
      flush().then(function () {
        invoke('lyric_settings_close').catch(function () { });
      });
    });
  }

  function boot() {
    var sel = $('#selFamily');
    FAMILIES.forEach(function (f) {
      var o = document.createElement('option');
      o.value = f; o.textContent = f;
      sel.appendChild(o);
    });

    invoke('lyric_style_get').then(function (s) {
      st = Object.assign({}, DEFAULTS, s || {});
      if (FAMILIES.indexOf(st.fontFamily) < 0) {
        var o = document.createElement('option');
        o.value = st.fontFamily; o.textContent = st.fontFamily;
        sel.appendChild(o);
      }
      sync();
    }).catch(function () {
      st = Object.assign({}, DEFAULTS);
      sync();
    });

    bind();
  }

  boot();
})();
