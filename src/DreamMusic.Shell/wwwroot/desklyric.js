/* 桌面歌词条的前端：只做三件事——显示当前/下一句、把按钮转成 {cmd}、记住自己的位置与字号。 */
(function () {
  'use strict';

  var $ = function (s) { return document.querySelector(s); };
  var el = {
    root: $('#dl'),
    cur: $('#dlCur'),
    next: $('#dlNext'),
    play: $('#dlPlay'),
    size: $('#dlSize'),
    opacity: $('#dlOpacity'),
    two: $('#dlTwo'),
    lock: $('#dlLock'),
    lines: $('#dlLines')
  };

  var KEY = 'dm-desklyric';
  /* 位置不在前端存：拖动是原生做的，坐标由宿主在拖完后自己读盘/落盘 */
  var st = { size: '30', opacity: 100, two: true };
  try { Object.assign(st, JSON.parse(localStorage.getItem(KEY) || '{}')); } catch (e) {}

  function save() {
    try { localStorage.setItem(KEY, JSON.stringify(st)); } catch (e) {}
  }

  function apply() {
    el.root.style.setProperty('--size', st.size + 'px');
    el.lines.style.opacity = String(st.opacity / 100);
    el.next.hidden = !st.two;
    el.two.classList.toggle('is-on', !!st.two);
    el.size.value = st.size;
    el.opacity.value = String(st.opacity);
  }

  function post(msg) {
    try { window.chrome && window.chrome.webview && window.chrome.webview.postMessage(msg); } catch (e) {}
  }

  el.lines.addEventListener('mousedown', function (e) {
    if (e.button !== 0 || e.target.closest('.dl__bar')) return;
    post({ cmd: 'drag' });
  });

  /* ---------- 控制条 ---------- */
  el.play.addEventListener('click', function () { post({ cmd: 'toggle' }); });
  document.querySelector('[data-act="prev"]').addEventListener('click', function () { post({ cmd: 'prev' }); });
  document.querySelector('[data-act="next"]').addEventListener('click', function () { post({ cmd: 'next' }); });
  document.querySelector('[data-act="close"]').addEventListener('click', function () { post({ cmd: 'lyric-hidden' }); });

  el.two.addEventListener('click', function () {
    st.two = !st.two; save(); apply();
  });

  el.size.addEventListener('change', function () {
    st.size = el.size.value; save(); apply();
  });

  el.opacity.addEventListener('input', function () {
    st.opacity = Number(el.opacity.value) || 100;
    el.lines.style.opacity = String(st.opacity / 100);
  });
  el.opacity.addEventListener('change', save);

  el.lock.addEventListener('click', function () {
    el.lock.classList.add('is-on');
    /* 锁上就整窗穿透，条上的按钮也就点不到了——解锁走托盘菜单 */
    post({ cmd: 'lyric-lock', on: true });
  });

  /* ---------- 收宿主的消息 ---------- */
  function render(d) {
    var cur = d.cur || '';
    el.root.classList.toggle('is-empty', !d.has);
    el.cur.textContent = d.has ? (cur || '♪') : '暂无歌词';
    el.next.textContent = d.next || '';
    el.play.textContent = d.playing ? '⏸' : '▶';
  }

  /* 不靠宿主推事件：第二块窗口里事件绑定不稳（初始化脚本可能早于 __TAURI__ 注入），
     直接每 300ms 拉一次状态，payload 只有两行字，代价可以忽略 */
  async function poll() {
    try {
      var core = window.__TAURI__ && window.__TAURI__.core;
      if (core) render(await core.invoke('lyric_state'));
    } catch (e) {}
    setTimeout(poll, 300);
  }

  apply();
  poll();
})();
