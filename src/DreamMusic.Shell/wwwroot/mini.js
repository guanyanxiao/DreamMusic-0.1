/* 迷你条：只显示、只转发，状态靠轮询宿主（第二块窗口里事件绑定不稳，见 desklyric.js） */
(function () {
  'use strict';

  var $ = function (s) { return document.querySelector(s); };
  var el = {
    root: $('#m'),
    coverBox: $('#mCoverBox'),
    cover: $('#mCover'),
    title: $('#mTitle'),
    artist: $('#mArtist'),
    play: $('#mPlay'),
    prog: $('#mProg')
  };

  var shownTitle = null;

  /* 宽度：C# 那边是 DesiredWidth() 量歌名再 FitWidth()，这里换成 canvas 量同一套字体，
     报给宿主去改窗口宽度——收缩态只留「封面 + 歌名 + 三键」，悬停才往右长 85px */
  var mctx = document.createElement('canvas').getContext('2d');
  var lastFit = '';

  function fit() {
    var core = window.__TAURI__ && window.__TAURI__.core;
    if (!core) return;
    mctx.font = '700 13px "Microsoft YaHei UI", "Microsoft YaHei", "PingFang SC", sans-serif';
    var tw = mctx.measureText(el.title.textContent || '').width;
    var hover = el.root.matches(':hover') || el.root.classList.contains('bar-pin');
    var key = tw.toFixed(1) + '|' + hover;
    if (key === lastFit) return;
    lastFit = key;
    core.invoke('mini_fit', { tw: tw, hover: hover }).catch(function () {});
  }

  el.root.addEventListener('mouseenter', fit);
  el.root.addEventListener('mouseleave', fit);

  function post(msg) {
    try { window.chrome && window.chrome.webview && window.chrome.webview.postMessage(msg); } catch (e) {}
  }

  /* 拖动：按住条子空白处（以及封面/歌名）走原生拖动，按钮上不算 */
  el.root.addEventListener('mousedown', function (e) {
    if (e.button !== 0 || e.target.closest('button')) return;
    post({ cmd: 'drag' });
  });

  el.root.addEventListener('dblclick', function (e) {
    if (e.target.closest('button')) return;
    post({ cmd: 'mini-open' });
  });

  el.root.addEventListener('click', function (e) {
    var b = e.target.closest('button');
    if (!b) return;
    var act = b.getAttribute('data-act');
    if (act === 'lyric') post({ cmd: 'desktop-lyric' });
    else if (act === 'open') post({ cmd: 'mini-open' });
    else if (act === 'close') post({ cmd: 'mini-close' });
    else post({ cmd: act });
  });

  function paint(d) {
    var has = !!d.title;
    el.root.classList.toggle('is-empty', !has);
    el.title.textContent = has ? d.title : '未在播放';
    el.artist.textContent = d.artist || '';
    el.root.classList.toggle('is-playing', !!d.playing);
    el.prog.style.width = d.dur > 0 ? ((d.pos / d.dur) * 100).toFixed(1) + '%' : '0';
    fit();
    if (has && d.title !== shownTitle) {
      shownTitle = d.title;
      el.coverBox.classList.remove('is-empty');
      el.cover.removeAttribute('src');
      loadCover();
    }
    if (!has) {
      shownTitle = null;
      el.coverBox.classList.add('is-empty');
    }
  }

  async function loadCover() {
    try {
      var core = window.__TAURI__ && window.__TAURI__.core;
      if (!core) return;
      var url = await core.invoke('mini_cover');
      if (url) el.cover.src = url;
      else el.coverBox.classList.add('is-empty');
    } catch (e) {}
  }

  async function poll() {
    try {
      var core = window.__TAURI__ && window.__TAURI__.core;
      if (core) paint(await core.invoke('mini_state'));
    } catch (e) {}
    setTimeout(poll, 400);
  }

  poll();
})();
