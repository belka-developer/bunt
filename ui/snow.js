/* Снег для окна Бунта.
   Снежинки «остаются на месте» в пространстве экрана, когда окно двигают, а потом по инерции догоняют его,
   как снег в шаре. Упавший снег копится сугробом внизу окна и медленно тает; если окно двигать быстро,
   сугроб сдувает. Включается в «Настройки → Визуальные настройки». */
(function () {
  'use strict';

  var STORAGE_KEY = 'bunt-snow';
  var DENSITY = 6500;      /* одна снежинка на столько px² окна */
  var MIN_FLAKES = 30;
  var MAX_FLAKES = 180;
  var MAX_JUMP = 500;      /* сдвиг окна за одно событие больше этого считаем «телепортом» (сворачивание, привязка к краю) и игнорируем */
  var MAX_SPEED = 1400;    /* потолок инерционной скорости снежинки, px/с */

  /* сугроб внизу окна */
  var COL = 4;             /* ширина столбца сугроба, px */
  var PILE_MAX = 12;       /* максимальная высота сугроба, px */
  var MELT_BASE = 0.03;    /* таяние, px/с: постоянная часть... */
  var MELT_REL = 0.012;    /* ...и доля высоты в секунду (чем выше слой, тем быстрее тает) */
  var FLAKE_AREA = 2.6;    /* сколько «снега» (px² на r²) даёт упавшая снежинка: от этого зависит, какой высоты сугроб держится в равновесии с таянием */
  var SLOPE = 1.4;         /* наибольшая разница высот соседних столбцов, px: угол естественного откоса */
  var SHAKE_MIN = 350;     /* скорость окна (px/с), с которой начинает сдувать сугроб */
  var PUFF_AREA = 18;      /* сколько снега из сугроба уходит в одну сдутую снежинку, px² */
  var MAX_PUFFS = 80;

  var T = window.__TAURI__;
  var appWindow = null;
  try { appWindow = T && T.window && T.window.getCurrentWindow ? T.window.getCurrentWindow() : null; } catch (_) {}

  var canvas = document.createElement('canvas');
  canvas.id = 'snowCanvas';
  canvas.setAttribute('aria-hidden', 'true');
  /* z-index 15: выше обычного содержимого, но ниже выпадающих списков (20), окон (40) и уведомлений (50) */
  canvas.style.cssText = 'position:fixed;left:0;top:0;width:100%;height:100%;pointer-events:none;z-index:15;display:none';
  document.body.appendChild(canvas);
  var ctx = canvas.getContext('2d');

  var W = 0, H = 0, dpr = 1;
  var flakes = [];
  var pile = new Float32Array(0);   /* высота сугроба по столбцам, px */
  var puffs = [];                   /* снежинки, сдутые с сугроба */
  var puffBudget = 0;
  var pileFill = null;
  var sprite = null;
  var enabled = false, running = false, raf = 0, lastT = 0;

  /* положение окна на экране (CSS-пиксели) и накопленный с прошлого кадра сдвиг */
  var pos = null, pendX = 0, pendY = 0;
  var polling = !appWindow || !appWindow.onMoved;   /* вне Tauri (обычный браузер) читаем window.screenX/Y */

  function onWindowPos(x, y) {
    if (pos && running) {
      var dx = x - pos.x, dy = y - pos.y;
      if (Math.abs(dx) <= MAX_JUMP && Math.abs(dy) <= MAX_JUMP) { pendX += dx; pendY += dy; }
    }
    pos = { x: x, y: y };
  }

  function listenTauri() {
    if (polling) return;
    var ratio = function () { return window.devicePixelRatio || 1; };
    try {
      appWindow.outerPosition().then(function (p) {
        if (!pos) onWindowPos(p.x / ratio(), p.y / ratio());
      }).catch(function () {});
      appWindow.onMoved(function (e) {
        var p = e.payload;
        onWindowPos(p.x / ratio(), p.y / ratio());
      }).catch(function () { polling = true; });
    } catch (_) { polling = true; }
  }

  function isLight() { return document.documentElement.getAttribute('data-theme') === 'light'; }

  function makeSprite() {
    var light = isLight();
    var s = document.createElement('canvas');
    s.width = s.height = 32;
    var c = s.getContext('2d');
    var g = c.createRadialGradient(16, 16, 0, 16, 16, 16);
    g.addColorStop(0, 'rgba(255,255,255,1)');
    g.addColorStop(0.45, light ? 'rgba(140,178,206,0.95)' : 'rgba(232,244,255,0.85)');
    g.addColorStop(1, light ? 'rgba(140,178,206,0)' : 'rgba(232,244,255,0)');
    c.fillStyle = g;
    c.beginPath(); c.arc(16, 16, 16, 0, Math.PI * 2); c.fill();
    return s;
  }

  function makePileFill() {
    var g = ctx.createLinearGradient(0, H - PILE_MAX, 0, H);
    if (isLight()) { g.addColorStop(0, 'rgba(196,219,236,0.95)'); g.addColorStop(1, 'rgba(150,185,212,0.95)'); }
    else { g.addColorStop(0, 'rgba(246,251,255,0.92)'); g.addColorStop(1, 'rgba(206,224,240,0.92)'); }
    return g;
  }

  function refreshTheme() { sprite = makeSprite(); if (H) pileFill = makePileFill(); }

  function spawn(anywhere) {
    var z = Math.random();                  /* 0 — далеко, 1 — близко */
    return {
      x: Math.random() * W,
      y: anywhere ? Math.random() * H : -12,
      r: 1.3 + z * 2.6,                     /* размер, px */
      a: 0.35 + z * 0.55,                   /* прозрачность */
      fall: 14 + z * 30,                    /* скорость падения, px/с */
      sway: 5 + Math.random() * 9,          /* качание из стороны в сторону, px/с */
      sf: 0.6 + Math.random() * 0.9,
      ph: Math.random() * Math.PI * 2,
      c: 0.7 - z * 0.55,                    /* насколько снежинку увлекает за собой окно: ближние остаются на месте, дальние едут с окном */
      tau: 0.2 + z * 0.6 + Math.random() * 0.15, /* за сколько секунд «воздух» разгоняет снежинку до скорости окна: лёгкие дальние быстрее, тяжёлые ближние медленнее */
      ux: 0, uy: 0                          /* скорость снежинки относительно экрана, px/с */
    };
  }

  /* ---- сугроб ---- */

  function pileAt(x) {
    var n = pile.length;
    if (!n) return 0;
    var p = x / COL, i = Math.floor(p), t = p - i;
    var a = pile[Math.max(0, Math.min(n - 1, i))], b = pile[Math.max(0, Math.min(n - 1, i + 1))];
    return a + (b - a) * t;
  }

  /* упавшая снежинка кладёт «площадь» area на несколько соседних столбцов (треугольным ядром) */
  function addSnow(x, area) {
    var spread = 3, c = Math.round(x / COL), sum = (spread + 1) * (spread + 1), i;
    for (i = -spread; i <= spread; i++) {
      var ci = c + i;
      if (ci < 0 || ci >= pile.length) continue;
      pile[ci] = Math.min(PILE_MAX, pile[ci] + area / COL * (spread + 1 - Math.abs(i)) / sum);
    }
  }

  /* крутые перепады оседают в стороны: так сугроб не вытягивается в иглы */
  function relax() {
    for (var pass = 0; pass < 2; pass++) {
      for (var i = 0; i < pile.length - 1; i++) {
        var d = pile[i] - pile[i + 1], m;
        if (d > SLOPE) { m = (d - SLOPE) * 0.5; pile[i] -= m; pile[i + 1] += m; }
        else if (d < -SLOPE) { m = (-d - SLOPE) * 0.5; pile[i] += m; pile[i + 1] -= m; }
      }
    }
  }

  function melt(dt) {
    for (var i = 0; i < pile.length; i++) {
      var h = pile[i];
      if (h > 0) { h -= (MELT_BASE + h * MELT_REL) * dt; pile[i] = h > 0.02 ? h : 0; }
    }
  }

  /* быстрое движение окна сдувает снег с сугроба: часть уходит в летящие снежинки */
  function shake(wx, wy, dt) {
    var speed = Math.sqrt(wx * wx + wy * wy);
    if (speed <= SHAKE_MIN) return;
    var take = Math.min(1, (speed - SHAKE_MIN) / 1500) * 1.8 * dt, i;
    for (i = 0; i < pile.length; i++) {
      var h = pile[i];
      if (h > 0) { pile[i] = h * (1 - take); puffBudget += h * take * COL; }
    }
    var left = 4;                                 /* не больше нескольких новых снежинок за кадр */
    while (puffBudget >= PUFF_AREA && left > 0 && puffs.length < MAX_PUFFS) {
      puffBudget -= PUFF_AREA; left--;
      var x = Math.random() * W;
      puffs.push({
        x: x, y: H - pileAt(x) - 1,
        vx: Math.max(-350, Math.min(350, -wx * 0.25)) + (Math.random() - 0.5) * 80,
        vy: -(40 + Math.random() * 110),
        r: 1.2 + Math.random() * 1.6, age: 0, life: 0.8 + Math.random() * 0.9
      });
    }
    puffBudget = Math.min(puffBudget, PUFF_AREA * 4);
  }

  function stepPuffs(dt, dx, dy) {
    for (var i = puffs.length - 1; i >= 0; i--) {
      var p = puffs[i];
      p.age += dt;
      p.vy += 220 * dt;
      p.vx *= 1 - Math.min(1, 1.5 * dt);
      p.x += p.vx * dt - dx * 0.8;
      p.y += p.vy * dt - dy * 0.8;
      if (p.age >= p.life || p.y > H + 20 || p.x < -20 || p.x > W + 20) puffs.splice(i, 1);
    }
  }


  /* ---- снежки и снеговик ----
     5 щелчков по сугробу рядом друг с другом лепят снежок. Снежок можно катать (он растёт) и бросать.
     Отпущенный на другой снежок встаёт с ним в фигуру: крупные снизу. Двойной щелчок рассыпает фигуру. */

  var CLICKS = 5, NEAR = 45;       /* щелчков на снежок и насколько близко они должны быть, px */
  var R_MIN = 9, R_MAX = 40;       /* радиус снежка */
  var BASE_MIN = 30, SIZES = [1, 0.75, 0.55];  /* снеговик: наименьший нижний шар и доли радиуса снизу вверх */
  var MAX_BALLS = 9;
  var balls = [];                  /* фигуры: {x, y (низ), vx, vy, parts: [{r, a}]}, parts снизу вверх */
  var lump = null;                 /* недолепленный снежок: {x, n, t} */
  var drag = null;                 /* {b, ox, oy, t} */
  var swallowClick = false;

  function baseR(b) { return b.parts[0].r; }
  function partY(b, i) {
    var y = b.y - b.parts[0].r;
    for (var k = 1; k <= i; k++) y -= (b.parts[k - 1].r + b.parts[k].r) * 0.82;
    return y;
  }

  function ballAt(x, y) {
    for (var i = balls.length - 1; i >= 0; i--) {
      var b = balls[i];
      for (var j = 0; j < b.parts.length; j++) {
        var dx = x - b.x, dy = y - partY(b, j), r = b.parts[j].r + 3;
        if (dx * dx + dy * dy <= r * r) return b;
      }
    }
    return null;
  }

  function snowAt(x, y) {
    if (lump && Math.abs(x - lump.x) <= NEAR && y >= H - 24) return true;
    var h = pileAt(x);
    return h >= 2 && y >= H - h - 8;
  }

  function burst(x, y, n) {
    for (var i = 0; i < n && puffs.length < MAX_PUFFS; i++) {
      puffs.push({ x: x, y: y, vx: (Math.random() - 0.5) * 140, vy: -(30 + Math.random() * 90),
        r: 1 + Math.random() * 1.6, age: 0, life: 0.4 + Math.random() * 0.5 });
    }
  }

  function scoop(x, half, part) {
    for (var i = Math.max(0, Math.floor((x - half) / COL)); i < pile.length && i * COL <= x + half; i++) pile[i] *= 1 - part;
  }

  function pat(x) {
    var now = performance.now();
    if (!lump || Math.abs(x - lump.x) > NEAR || now - lump.t > 6000) lump = { x: x, n: 0 };
    lump.n++; lump.t = now;
    scoop(lump.x, 14, 0.15);
    burst(x, H - pileAt(x) - 3, 5);
    if (lump.n < CLICKS) return;
    if (balls.length >= MAX_BALLS) balls.shift();
    balls.push({ x: Math.max(R_MIN, Math.min(W - R_MIN, lump.x)), y: H, vx: 0, vy: -140, parts: [{ r: R_MIN, a: 0 }] });
    lump = null;
  }

  function roll(b, dx) {
    var p = b.parts[0];
    p.a += dx / p.r;
    if (b.y < H - 1) return;
    var snow = pileAt(b.x);
    p.r = Math.min(R_MAX, p.r + Math.abs(dx) * (0.12 + snow * 0.06) / p.r);
    if (snow > 0.5) scoop(b.x, p.r * 0.4, Math.min(0.1, Math.abs(dx) * 0.008));
  }

  function join(b) {
    for (var i = 0; i < balls.length; i++) {
      var o = balls[i];
      if (o === b || o.parts.length + b.parts.length > 3) continue;
      var touch = false;
      for (var j = 0; j < o.parts.length; j++) {
        var dx = b.x - o.x, dy = b.y - baseR(b) - partY(o, j), d = (b.parts[0].r + o.parts[j].r) * 0.95;
        if (dx * dx + dy * dy < d * d) touch = true;
      }
      if (!touch) continue;
      o.parts = o.parts.concat(b.parts).sort(function (p, q) { return q.r - p.r; });
      var base = Math.max(BASE_MIN, o.parts[0].r);
      o.parts.forEach(function (p, k) { p.r = base * SIZES[k]; });
      o.x = Math.max(base, Math.min(W - base, o.x));
      o.vx = 0;
      balls.splice(balls.indexOf(b), 1);
      burst(o.x, partY(o, o.parts.length - 1), 14);
      return;
    }
  }

  function stepBalls(dt) {
    if (lump && performance.now() - lump.t > 6000) lump = null;
    for (var i = 0; i < balls.length; i++) {
      var b = balls[i], r = baseR(b);
      if (drag && drag.b === b) continue;
      var x0 = b.x;
      b.vy += 900 * dt;
      b.y += b.vy * dt;
      if (b.y >= H) { b.y = H; b.vy = b.vy > 160 ? -b.vy * 0.25 : 0; }
      b.x += b.vx * dt;
      b.vx *= Math.exp(-(b.parts.length > 1 ? 8 : 1.6) * dt);
      if (b.x < r) { b.x = r; b.vx = Math.abs(b.vx) * 0.5; }
      else if (b.x > W - r) { b.x = W - r; b.vx = -Math.abs(b.vx) * 0.5; }
      if (b.parts.length === 1) roll(b, b.x - x0);
    }
  }

  function dot(x, y, r, color) {
    ctx.fillStyle = color;
    ctx.beginPath(); ctx.arc(x, y, r, 0, Math.PI * 2); ctx.fill();
  }

  function drawBall(x, y, r) {
    var light = isLight();
    var g = ctx.createRadialGradient(x - r * 0.3, y - r * 0.35, r * 0.2, x, y, r);
    g.addColorStop(0, '#ffffff');
    g.addColorStop(0.7, '#ffffff');
    g.addColorStop(1, light ? '#c4d8e8' : '#dbe7f1');
    dot(x, y, r, g);
    if (light) { ctx.strokeStyle = '#7fa3c0'; ctx.lineWidth = 1; ctx.stroke(); }
  }

  function drawFigure(b) {
    for (var i = 0; i < b.parts.length; i++) drawBall(b.x, partY(b, i), b.parts[i].r);
    var p = b.parts[0];
    if (b.parts.length > 1) return;
    for (var k = 0; k < 3; k++) {
      var a = p.a + k * 2.1, d = p.r * (0.35 + 0.15 * k);
      dot(b.x + Math.cos(a) * d, b.y - p.r + Math.sin(a) * d, p.r * 0.08, 'rgba(120,160,195,0.3)');
    }
  }

  function drawBalls() {
    if (lump) drawBall(lump.x, H - pileAt(lump.x) - 1, 2 + lump.n * 1.4);
    balls.forEach(drawFigure);
  }

  /* Холст пропускает мышь насквозь, поэтому события ловим на окне, раньше интерфейса. */
  function covered(target) {
    var modal = document.getElementById('modal');
    return (modal && !modal.hidden) || !!(target.closest && target.closest('.toasts, [role="listbox"]'));
  }

  function setCursor(c) { document.documentElement.style.cursor = c; }

  function onDown(e) {
    swallowClick = false;
    if (!running || e.button !== 0 || covered(e.target)) return;
    var x = e.clientX, y = e.clientY, b = ballAt(x, y);
    if (b) {
      drag = { b: b, ox: b.x - x, oy: b.y - y, t: performance.now() };
      b.vx = b.vy = 0;
      setCursor('grabbing');
    } else if (snowAt(x, y) && !(e.target.closest && e.target.closest('button, a, input, select, textarea, label, [role="button"], [role="switch"]'))) {
      pat(x);
    } else return;
    swallowClick = true;
    e.preventDefault(); e.stopPropagation();
  }

  function onMove(e) {
    if (!running) return;
    if (!drag) {
      if (!covered(e.target) && ballAt(e.clientX, e.clientY)) setCursor('grab');
      else if (document.documentElement.style.cursor) setCursor('');
      return;
    }
    if (!(e.buttons & 1)) { onUp(); return; }
    var b = drag.b, r = baseR(b), now = performance.now(), x0 = b.x;
    b.x = Math.max(r, Math.min(W - r, e.clientX + drag.ox));
    b.y = Math.min(H, e.clientY + drag.oy);
    if (b.parts.length === 1) roll(b, b.x - x0);
    b.vx = Math.max(-500, Math.min(500, (b.x - x0) / Math.max(0.008, (now - drag.t) / 1000)));
    drag.t = now;
  }

  function onUp() {
    if (!drag) return;
    var b = drag.b;
    if (performance.now() - drag.t > 80) b.vx = 0;
    drag = null;
    setCursor('');
    join(b);
  }

  function onClick(e) {
    if (swallowClick && e.detail) { swallowClick = false; e.preventDefault(); e.stopPropagation(); }
  }

  function onDblClick(e) {
    var b = running && !covered(e.target) && ballAt(e.clientX, e.clientY);
    if (!b) return;
    b.parts.forEach(function (p, i) { burst(b.x, partY(b, i), 18); });
    balls.splice(balls.indexOf(b), 1);
    e.preventDefault(); e.stopPropagation();
  }

  window.addEventListener('pointerdown', onDown, true);
  window.addEventListener('pointermove', onMove, true);
  window.addEventListener('pointerup', onUp, true);
  window.addEventListener('pointercancel', onUp, true);
  window.addEventListener('click', onClick, true);
  window.addEventListener('dblclick', onDblClick, true);

  function resize() {
    var w = window.innerWidth, h = window.innerHeight;
    if (w < 1 || h < 1) return;
    var sx = W ? w / W : 1, sy = H ? h / H : 1;
    W = w; H = h; dpr = window.devicePixelRatio || 1;
    canvas.width = Math.round(w * dpr);
    canvas.height = Math.round(h * dpr);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    flakes.forEach(function (f) { f.x *= sx; f.y *= sy; });
    var want = Math.max(MIN_FLAKES, Math.min(MAX_FLAKES, Math.round(w * h / DENSITY)));
    while (flakes.length < want) flakes.push(spawn(true));
    if (flakes.length > want) flakes.length = want;

    var cols = Math.ceil(w / COL) + 1;
    if (cols !== pile.length) {            /* ширина окна изменилась: переносим сугроб на новую сетку столбцов */
      var np = new Float32Array(cols);
      if (pile.length) for (var i = 0; i < cols; i++) np[i] = pile[Math.min(pile.length - 1, Math.round(i * (pile.length - 1) / Math.max(1, cols - 1)))];
      pile = np;
    }
    pileFill = makePileFill();
  }

  /* ---- физика и отрисовка ---- */

  function step(dt, t) {
    var dx = pendX, dy = pendY;                 /* на сколько сдвинулось окно с прошлого кадра */
    pendX = pendY = 0;
    var wx = dx / dt, wy = dy / dt;             /* скорость окна, px/с */
    var m = 12, w2 = W + 2 * m;

    for (var i = 0; i < flakes.length; i++) {
      var f = flakes[i];
      /* воздух в окне тянет снежинку к скорости окна (с запасом c и задержкой tau): пока окно двигают, она отстаёт,
         а когда окно остановили, ещё немного летит в ту же сторону */
      var k = 1 - Math.exp(-dt / f.tau);
      f.ux += (f.c * wx - f.ux) * k;
      f.uy += (f.c * wy - f.uy) * k;
      f.ux = Math.max(-MAX_SPEED, Math.min(MAX_SPEED, f.ux));
      f.uy = Math.max(-MAX_SPEED, Math.min(MAX_SPEED, f.uy));

      /* положение в окне = скорость на экране минус сдвиг самого окна */
      f.x += f.ux * dt - dx + Math.sin(t * f.sf + f.ph) * f.sway * dt;
      f.y += f.uy * dt - dy + f.fall * dt;

      if (f.x < -m || f.x > W + m) f.x = ((f.x + m) % w2 + w2) % w2 - m;

      if (f.y >= H - pileAt(f.x) - f.r * 0.3) {
        /* долетела до сугроба (или окно «наехало» на неё снизу): вливается в него, а сверху появляется новая */
        addSnow(f.x, f.r * f.r * FLAKE_AREA);
        f.x = Math.random() * W;
        f.y = -f.r - Math.random() * 14 - Math.max(0, -dy) * Math.random();
        f.ux = f.uy = 0;
      } else if (f.y < -m) {
        /* окно уехало вниз, снежинка осталась выше окна: на открывшемся снизу месте появляется другая */
        f.x = Math.random() * W;
        f.y = H - pileAt(f.x) - 4 - Math.random() * Math.max(10, dy);
      }
    }

    melt(dt);
    relax();
    shake(wx, wy, dt);
    stepPuffs(dt, dx, dy);
    stepBalls(dt);
  }

  function draw() {
    ctx.clearRect(0, 0, W, H);
    var i, f, d;
    for (i = 0; i < flakes.length; i++) {
      f = flakes[i];
      ctx.globalAlpha = f.a;
      d = f.r * 3;
      ctx.drawImage(sprite, f.x - d / 2, f.y - d / 2, d, d);
    }
    for (i = 0; i < puffs.length; i++) {
      f = puffs[i];
      ctx.globalAlpha = 0.85 * (1 - f.age / f.life);
      d = f.r * 3;
      ctx.drawImage(sprite, f.x - d / 2, f.y - d / 2, d, d);
    }
    ctx.globalAlpha = 1;

    var any = false;
    for (i = 0; i < pile.length; i++) if (pile[i] > 0.05) { any = true; break; }
    if (any) {
      ctx.beginPath();
      ctx.moveTo(0, H);
      for (i = 0; i < pile.length; i++) ctx.lineTo(i * COL, H - pile[i]);
      ctx.lineTo(W, H - pile[pile.length - 1]);
      ctx.lineTo(W, H);
      ctx.closePath();
      ctx.fillStyle = pileFill;
      ctx.fill();
    }
    drawBalls();
  }

  function frame(now) {
    raf = requestAnimationFrame(frame);
    var dt = Math.min((now - lastT) / 1000, 0.05) || 0.016;
    lastT = now;
    if (polling) onWindowPos(window.screenX, window.screenY);
    step(dt, now / 1000);
    draw();
  }

  function start() {
    if (running || !enabled || document.hidden) return;
    sprite = sprite || makeSprite();
    canvas.style.display = 'block';
    resize();
    pendX = pendY = 0;
    if (polling) pos = null;
    running = true;
    lastT = performance.now();
    raf = requestAnimationFrame(frame);
  }

  function pause() {
    running = false;
    drag = null;
    setCursor('');
    cancelAnimationFrame(raf);
  }

  function setEnabled(on, persist) {
    var was = enabled;
    enabled = !!on;
    if (persist !== false) { try { localStorage.setItem(STORAGE_KEY, String(enabled)); } catch (_) {} }
    var toggle = document.getElementById('snowSwitch');
    if (toggle) toggle.setAttribute('aria-checked', String(enabled));
    if (enabled) {
      if (!was) { pile = new Float32Array(pile.length); puffs = []; puffBudget = 0; balls = []; lump = null; }   /* после включения сугроб растёт с нуля */
      start();
    } else { pause(); canvas.style.display = 'none'; }
  }

  /* Начальное состояние: сохранённое, а если его нет — включено, кроме случая «уменьшить движение» в системе */
  var stored = null;
  try { stored = localStorage.getItem(STORAGE_KEY); } catch (_) {}
  var reduce = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;

  listenTauri();
  window.addEventListener('resize', function () { if (running) resize(); });
  document.addEventListener('visibilitychange', function () { if (document.hidden) pause(); else start(); });
  if (window.MutationObserver) {
    new MutationObserver(refreshTheme).observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
  }
  var toggle = document.getElementById('snowSwitch');
  if (toggle) toggle.addEventListener('click', function () { setEnabled(!enabled); });

  /* Новогодняя гирлянда автоматически меняет режимы: золото, красный, зелёный, лёд. */
  var newYearBadge = document.getElementById('newYearBadge');
  var newYearModes = ['mode-gold', 'mode-red', 'mode-green', 'mode-ice'];
  var newYearMode = 0;
  function cycleNewYearMode() {
    if (!newYearBadge) return;
    newYearModes.forEach(function (mode) { newYearBadge.classList.remove(mode); });
    newYearBadge.classList.add(newYearModes[newYearMode]);
    newYearMode = (newYearMode + 1) % newYearModes.length;
  }
  if (newYearBadge) {
    cycleNewYearMode();
    window.setInterval(cycleNewYearMode, 1800);
  }

  window.BuntSnow = { setEnabled: setEnabled, isEnabled: function () { return enabled; } };
  setEnabled(stored === null ? !reduce : stored === 'true', false);
})();
