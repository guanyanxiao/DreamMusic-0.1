/* =============================================================
   liquidglass.js —— 界面风格层（经典 / 液态玻璃）
   -------------------------------------------------------------
   · 经典是父级：下面的材质、配色、封面形状都是经典的小卡片，
     点任意一张小卡会自动把父级切回经典（claimClassic）。
   · 全透明档永远优先：data-profile="clear" 时本层全部样式让位，
     只保留风格选择本身，不往页面铺任何底色或模糊。
   · 从全透明点「液态玻璃」时恢复上次用过的非透明材质；
     全透明的透明逻辑仍归经典 + clear，不受影响。
   ============================================================= */
(function () {
  'use strict';

  var KEY = 'dm.style';
  var STYLES = [
    {
      id: 'classic',
      name: '经典',
      tag: '原有',
      desc: '现有界面与材质，26 套配色、8 套材质按原样叠加；下面选任意材质或配色小卡都回到这里。'
    },
    {
      id: 'liquid',
      name: '液态玻璃',
      tag: '新',
      desc: '虹彩流光底、巨幅玻璃唱片、全窗磨砂面板；材质与配色属于「经典」，点小卡会自动切回经典。'
    }
  ];

  function load() {
    try { return localStorage.getItem(KEY); } catch (e) { return null; }
  }
  function store(id) {
    try { localStorage.setItem(KEY, id); } catch (e) {}
  }
  function valid(id) {
    for (var i = 0; i < STYLES.length; i++) if (STYLES[i].id === id) return true;
    return false;
  }
  function current() {
    var v = document.body.getAttribute('data-style');
    return valid(v) ? v : 'classic';
  }
  function isClear() {
    return document.body.getAttribute('data-profile') === 'clear';
  }

  /* ---------------- 应用 ---------------- */
  function apply(id, persist) {
    if (!valid(id)) id = 'classic';
    document.body.setAttribute('data-style', id);
    if (persist !== false) store(id);
  }

  /* 小卡片是经典的子集：点了任意小卡，父级大卡片就归位到「经典」。
     同时把设置页上的两张风格卡高亮和提示条改过来（有的子卡点击不重绘设置页）。
     已在经典时什么也不做。 */
  function claimClassic() {
    if (current() !== 'liquid') return false;
    apply('classic', true);
    var cards = document.querySelectorAll('.style-card[data-style-set]');
    for (var i = 0; i < cards.length; i++) {
      var on = cards[i].getAttribute('data-style-set') === 'classic';
      cards[i].classList.toggle('is-on', on);
      cards[i].setAttribute('aria-pressed', on ? 'true' : 'false');
    }
    var notes = document.querySelectorAll('.style-child-note');
    for (var j = 0; j < notes.length; j++) if (notes[j].parentNode) notes[j].parentNode.removeChild(notes[j]);
    return true;
  }

  /* 全透明是独立的透明模式：在它之上点「液态玻璃」时，得先把材质
     恢复成上次用过的非透明档，不然液态样式被 clear 全部让位，点了像没反应。 */
  function leaveClear() {
    if (isClear() && window.DMProfile && typeof window.DMProfile.resumeOpaque === 'function') {
      window.DMProfile.resumeOpaque();
    }
  }

  /* ---------------- 设置页卡片 ---------------- */
  function previewHtml(id) {
    if (id === 'liquid') {
      return (
        '<span class="style-card__preview style-prev style-prev--liquid" aria-hidden="true">' +
          '<span class="style-prev__orb style-prev__orb--a"></span>' +
          '<span class="style-prev__orb style-prev__orb--b"></span>' +
          '<span class="style-prev__orb style-prev__orb--c"></span>' +
          '<span class="style-prev__disc"><i></i></span>' +
          '<span class="style-prev__glass style-prev__glass--top"></span>' +
          '<span class="style-prev__glass style-prev__glass--bar"></span>' +
        '</span>'
      );
    }
    return (
      '<span class="style-card__preview style-prev style-prev--classic" aria-hidden="true">' +
        '<span class="style-prev__side"></span>' +
        '<span class="style-prev__title"></span>' +
        '<span class="style-prev__sub"></span>' +
        '<span class="style-prev__cta"></span>' +
        '<span class="style-prev__cover"></span>' +
      '</span>'
    );
  }

  function render() {
    var cur = current();
    var cards = STYLES.map(function (s) {
      var on = s.id === cur;
      return (
        '<button type="button" class="style-card' + (on ? ' is-on' : '') + '" data-style-set="' + s.id + '"' +
          ' aria-pressed="' + (on ? 'true' : 'false') + '">' +
          previewHtml(s.id) +
          '<span class="style-card__meta">' +
            '<span class="style-card__top"><b>' + s.name + '</b><em>' + s.tag + '</em></span>' +
            '<span class="style-card__desc">' + s.desc + '</span>' +
          '</span>' +
        '</button>'
      );
    }).join('');

    var note = '';
    if (cur === 'liquid') {
      note = isClear()
        ? '<p class="style-clear-note style-child-note">当前是「全透明」：桌面透明优先，液态玻璃已让位；点下面的材质或配色小卡会自动切回「经典」。</p>'
        : '<p class="style-clear-note style-child-note">当前是「液态玻璃」；下面的材质方案、主题配色和封面形状属于「经典」，点任意一张小卡会自动切回「经典」。</p>';
    }

    return (
      '<div class="style-head">' +
        '<div class="ssub">界面风格</div>' +
        '<p class="snote">整套界面换一种视觉语言：背景、面板材质、播放页造型和控制一起变。下面的材质、配色与封面形状是「经典」的小卡片，点任意一张会自动切回经典；「全透明」仍保持原样的桌面透明。</p>' +
      '</div>' +
      '<div class="style-grid">' + cards + '</div>' + note
    );
  }

  /* ---------------- 事件与初始化 ---------------- */
  document.addEventListener('click', function (e) {
    var t = e.target && e.target.closest ? e.target.closest('[data-style-set]') : null;
    if (!t) return;
    e.preventDefault();
    var id = t.getAttribute('data-style-set');
    if (id === 'liquid') leaveClear();
    apply(id);
    if (typeof window.DMRepaintSettings === 'function') window.DMRepaintSettings();
  });

  function boot() {
    apply(load() || 'classic', false);
  }

  window.DMStyle = {
    list: STYLES,
    current: current,
    apply: apply,
    claimClassic: claimClassic,
    render: render
  };

  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', boot);
  else boot();
})();