/* Меню трея Бунта. Страницу показывает Rust (tray_menu.rs): здесь только отрисовка пунктов и отправка нажатий. */
(function () {
  'use strict';
  var T = window.__TAURI__;
  if (!T || !T.core) return;

  var list = document.getElementById('list');
  var tray = document.getElementById('tray');
  var ver = document.getElementById('ver');
  var NS = 'http://www.w3.org/2000/svg';

  /* [id действия, значок, подпись]; null — разделитель */
  var ITEMS = [
    ['open', 'home', 'Открыть Бунт'],
    ['elevate', 'shield', 'Дать Бунту права администратора'],
    null,
    ['go:discord', 'chat', 'Запрет Discord и YouTube'],
    ['go:telegram', 'plane', 'Запрет Telegram'],
    ['go:vless', 'net', 'VLESS'],
    ['go:proxy', 'wifi', 'Proxy'],
    ['go:wg', 'vpn', 'WireGuard / AmneziaWG'],
    ['go:dns', 'globe', 'DNS'],
    ['go:fptn', 'tunnel', 'FPTN'],
    null,
    ['go:updates', 'download', 'Обновления'],
    ['go:settings', 'sliders', 'Настройки'],
    null,
    ['quit', 'x', 'Выход']
  ];

  function icon(name) {
    var svg = document.createElementNS(NS, 'svg');
    svg.setAttribute('class', 'ic');
    svg.setAttribute('aria-hidden', 'true');
    var use = document.createElementNS(NS, 'use');
    use.setAttribute('href', '#i-' + name);
    svg.appendChild(use);
    return svg;
  }

  function row(item, info) {
    var li = document.createElement('li');
    li.setAttribute('role', 'none');
    var b = document.createElement('button');
    b.type = 'button';
    b.setAttribute('role', 'menuitem');
    b.setAttribute('data-id', item[0]);
    b.appendChild(icon(item[1]));
    var t = document.createElement('span');
    t.textContent = item[2];
    b.appendChild(t);
    if (item[0] === 'go:discord' && info.discord !== null && info.discord !== undefined) {
      var s = document.createElement('span');
      s.className = 'chk' + (info.discord ? '' : ' off');
      s.textContent = info.discord ? 'включён' : 'выключен';
      b.appendChild(s);
    }
    li.appendChild(b);
    return li;
  }

  function render(info) {
    list.textContent = '';
    ITEMS.forEach(function (item) {
      if (!item) {
        var sep = document.createElement('li');
        sep.className = 'sep';
        sep.setAttribute('role', 'separator');
        list.appendChild(sep);
        return;
      }
      // Пункт про права администратора нужен, только пока их нет
      if (item[0] === 'elevate' && info.admin) return;
      list.appendChild(row(item, info));
    });
    ver.textContent = 'Версия ' + info.version;
  }

  /* тема та же, что в главном окне: оно хранит её в localStorage, а хранилище у окон общее */
  function applyTheme() {
    var light = false;
    try { light = localStorage.getItem('bunt-ui-theme') === 'light'; } catch (_) {}
    document.documentElement.setAttribute('data-theme', light ? 'light' : 'dark');
  }

  function show() {
    applyTheme();
    T.core.invoke('tray_state').then(function (info) {
      render(info);
      // 20 — поля под тень (body { padding: 10px } в tray.css)
      var h = Math.ceil(tray.getBoundingClientRect().height) + 20;
      return T.core.invoke('tray_present', { height: h });
    }).catch(function () {});
  }
  window.trayShow = show;

  function hide() { T.core.invoke('tray_hide').catch(function () {}); }

  list.addEventListener('click', function (e) {
    var b = e.target.closest ? e.target.closest('button') : null;
    if (!b) return;
    T.core.invoke('tray_action', { id: b.getAttribute('data-id') }).catch(function () {});
  });

  document.addEventListener('keydown', function (e) {
    var items = Array.prototype.slice.call(list.querySelectorAll('button'));
    if (e.key === 'Escape') { hide(); return; }
    if (!items.length) return;
    var i = items.indexOf(document.activeElement);
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      items[(i + 1) % items.length].focus();
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      items[(i <= 0 ? items.length : i) - 1].focus();
    }
  });

  document.addEventListener('contextmenu', function (e) { e.preventDefault(); });

  show();
})();
