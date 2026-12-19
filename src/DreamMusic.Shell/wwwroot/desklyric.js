/* 桌面歌词条：显示/交互都照 C# LyricWindow 的口径。
   状态靠轮询宿主（第二块窗口里事件绑定不稳，见 docs/变更台账.md），200ms 一次。 */
(function () {
  'use strict';

  var $ = function (s) { return document.querySelector(s); };
  var dl = $('#dl');
  var body = $('#dlBody');
  var lnCur = $('#lnCur');
  var lnSub = $('#lnSub');
  var badge = $('#dlBadge');
  var icoPlay = $('#icoPlay');

  var core = function () { return window.__TAURI__ && window.__TAURI__.core; };
  function invoke(cmd, args) {
    var c = core();
    return c ? c.invoke(cmd, args || {}) : Promise.reject(new Error('no tauri'));
  }

  var lastKey = '';
  var lastPaint = '';
  var locked = false;

  /* 英文 run 判定：和 C# IsLatinChar 同一套（数字不算，数字要正立） */
  function isLatin(ch) {
    return /[A-Za-z'\-’,.!?;:"/&+=@#%*]/.test(ch);
  }

  /* 一行词上色：sung >= 0 才有字级时间戳，按字切开；
     竖排时把连续英文包成 .lat，让它侧倒横嵌而不是整框旋转 */
  function paint(el, text, sung, vertical, wholeColorClass) {
    el.innerHTML = '';
    var chars = Array.from(text || '');
    el.classList.remove('whole');
    if (!chars.length) return;

    if (sung < 0) {
      el.textContent = text;
      el.classList.add('whole');
      if (wholeColorClass) el.classList.add(wholeColorClass);
      return;
    }
    if (wholeColorClass) el.classList.remove(wholeColorClass);

    var i = 0;
    while (i < chars.length) {
      var latin = isLatin(chars[i]);
      var j = i;
      var s = '';
      while (j < chars.length && isLatin(chars[j]) === latin) { s += chars[j]; j++; }

      if (vertical && latin) {
        var w = document.createElement('span');
        var wPop = sung > i && sung - 1 < j;
        w.className = 'lat ch' + (i < sung ? ' on' : '') + (wPop ? ' ch--pop' : '');
        w.textContent = s;
        el.appendChild(w);
      } else {
        for (var k = i; k < j; k++) {
          var sp = document.createElement('span');
          sp.className = 'ch' + (k < sung ? ' on' : '') + (k === sung - 1 ? ' ch--pop' : '');
          sp.textContent = chars[k];
          el.appendChild(sp);
        }
      }
      i = j;
    }
  }

  function applyStyle(st) {
    if (!st) return;
    var s = dl.style;
    s.setProperty('--fs', (st.fontSize || 30) + 'px');
    s.setProperty('--op', String(st.opacity == null ? 0.96 : st.opacity));
    s.setProperty('--sw', (st.strokeWidth || 0) + 'px');
    s.setProperty('--sc', st.colorStroke || 'rgba(0,0,0,0.8)');
    s.setProperty('--cc', st.colorCurrent || '#fff');
    s.setProperty('--fc', st.colorFuture || 'rgba(255,255,255,0.62)');
    s.setProperty('--pc', st.colorPast || 'rgba(255,255,255,0.55)');
    s.setProperty('--ws', st.colorWordSung || '#fff');
    s.setProperty('--wu', st.colorWordUnsung || 'rgba(255,255,255,0.62)');
    s.setProperty('--ff', '"' + (st.fontFamily || 'Microsoft YaHei UI') + '", "Microsoft YaHei", "PingFang SC", sans-serif');
    s.setProperty('--fw', st.bold ? '700' : '400');
    s.setProperty('--fh', st.italic ? 'italic' : 'normal');

    dl.classList.toggle('vertical', !!st.vertical);
    dl.classList.toggle('single', (st.lineCount || 2) <= 1);
    dl.classList.toggle('has-bg', !!st.showBackdrop);
    setLocked(!!st.locked);
  }

  function setLocked(on) {
    if (locked === on) return;
    locked = on;
    dl.classList.toggle('locked', on);
  }

  function paintState(d) {
    if (d && d.style) applyStyle(d.style);
    if (d) {
      var ico = d.playing ? '&#xE769;' : '&#xE768;';
      if (icoPlay.dataset.ico !== ico) { icoPlay.dataset.ico = ico; icoPlay.innerHTML = ico; }
    }

    var st = (d && d.style) || {};
    var vertical = !!st.vertical;
    var useWord = st.wordHighlight !== false;

    var has = d && d.cur && d.cur.text;
    if (!has) {
      paint(lnCur, '♪ 梦之音乐　·　暂无歌词', -1, vertical, '');
      lnSub.textContent = '';
      return;
    }

    var sung = useWord && typeof d.cur.sung === 'number' ? d.cur.sung : -1;
    var sig = vertical + '\u0001' + sung + '\u0001' + d.cur.text;
    if (sig !== lastPaint) {
      lastPaint = sig;
      paint(lnCur, d.cur.text, sung, vertical, '');
    }

    /* 第二行：有译文就先给译文（LRC 同时间戳的第二条），否则按偏好给上一句/下一句 */
    var tr = (st.showTranslation !== false && d.cur.tr) ? d.cur.tr : '';
    if (tr) {
      lnSub.textContent = tr;
      lnSub.classList.add('whole');
      lnSub.style.color = 'var(--fc)';
    } else if (d.second && st.lineCount >= 2) {
      lnSub.textContent = d.second.text || '';
      lnSub.classList.add('whole');
      // 双行第二句：看的是"上一句"还是"下一句"，颜色分已播/未播
      lnSub.style.color = st.twoLineLayout === 'prev' ? 'var(--pc)' : 'var(--fc)';
    } else {
      lnSub.textContent = '';
    }
  }

  var busy = false;
  async function poll() {
    if (!busy) {
      busy = true;
      try { paintState(await invoke('lyric_state')); } catch (e) { }
      busy = false;
    }
    setTimeout(poll, 200);
  }

  /* ---------------- 交互 ---------------- */

  body.addEventListener('mousedown', function (e) {
    if (e.button !== 0 || locked) return;
    invoke('lyric_drag').catch(function () { });
  });

  body.addEventListener('dblclick', function () {
    if (locked) return;
    invoke('lyric_act', { action: 'settings' }).catch(function () { });
  });

  body.addEventListener('wheel', function (e) {
    e.preventDefault();
    invoke('lyric_volume', { up: e.deltaY < 0 }).catch(function () { });
  }, { passive: false });

  document.addEventListener('click', function (e) {
    var b = e.target.closest ? e.target.closest('.dl__btn') : null;
    if (!b) return;
    e.stopPropagation();
    invoke('lyric_act', { action: b.getAttribute('data-act') }).catch(function () { });
  });

  badge.addEventListener('click', function (e) {
    e.stopPropagation();
    invoke('lyric_act', { action: 'unlock' }).catch(function () { });
  });

  /* 宿主改样式时（设置窗 / 托盘解锁）走事件，事件不稳就靠轮询兜住 */
  try {
    var ev = window.__TAURI__ && window.__TAURI__.event;
    if (ev && ev.listen) {
      ev.listen('dm://lyric-style', function (e) { applyStyle(e.payload); });
    }
  } catch (e) { }

  poll();
})();
