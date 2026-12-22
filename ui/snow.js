(function () {
  'use strict';

  var DENSITY = 6500;
  var MIN_FLAKES = 30;
  var MAX_FLAKES = 180;
  var MAX_JUMP = 500;
  var MAX_SPEED = 1400;
  var COL = 4;
  var PILE_MAX = 12;
  var MELT_BASE = 0.03;
  var MELT_REL = 0.012;
  var FLAKE_AREA = 2.6;
  var SLOPE = 1.4;
  var SHAKE_MIN = 350;
  var PUFF_AREA = 18;
  var MAX_PUFFS = 80;
  var BLOCKS = '.panel, .card';
  var BLOCK_MAX = 4.5;
  var BLOCK_SHARE = 0.35;
  var BLOCK_PAD = 5;

  var T = window.__TAURI__;
  var appWindow = null;
  try { appWindow = T && T.window && T.window.getCurrentWindow ? T.window.getCurrentWindow() : null; } catch (_) {}

  var canvas = document.createElement('canvas');
  canvas.id = 'snowCanvas';
  canvas.setAttribute('aria-hidden', 'true');
  canvas.style.cssText = 'position:fixed;left:0;top:0;width:100%;height:100%;pointer-events:none;z-index:0;display:none';
  document.body.appendChild(canvas);
  var ctx = canvas.getContext('2d');

  var W = 0, H = 0, dpr = 1;
  var flakes = [], puffs = [], pile = new Float32Array(0);
  var puffBudget = 0, pileFill = null, sprite = null;
  var blockPiles = new WeakMap(), blockPositions = new WeakMap(), blocks = [];
  var enabled = false, running = false, raf = 0, lastT = 0;
  var pos = null, pendX = 0, pendY = 0;
  var FRAME_MS = 1000 / 30, BLOCKS_MS = 500, blocksAt = 0;
  var polling = !appWindow || !appWindow.onMoved;
  var reduceMotion = window.matchMedia && window.matchMedia('(prefers-reduced-motion: reduce)').matches;
  var snowSeasonActive = isSnowSeason(new Date());

  function isSnowSeason(date) {
    var month = date.getMonth(), day = date.getDate();
    return (month === 11 && day >= 15) || (month === 0 && day <= 14);
  }

  function onWindowPos(x, y) {
    var now = performance.now();
    if (pos) {
      var dx = x - pos.x, dy = y - pos.y;
      if (Math.abs(dx) <= MAX_JUMP && Math.abs(dy) <= MAX_JUMP) {
        if (running) {
          pendX += dx;
          pendY += dy;
        }
      }
    }
    pos = { x: x, y: y, time: now };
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

  function isLight() {
    return document.documentElement.getAttribute('data-theme') === 'light';
  }

  function refreshTheme() {
    var light = isLight(), surface = document.createElement('canvas');
    surface.width = surface.height = 32;
    var surfaceCtx = surface.getContext('2d');
    var gradient = surfaceCtx.createRadialGradient(16, 16, 0, 16, 16, 16);
    gradient.addColorStop(0, 'rgba(255,255,255,1)');
    gradient.addColorStop(0.45, light ? 'rgba(140,178,206,0.95)' : 'rgba(232,244,255,0.85)');
    gradient.addColorStop(1, light ? 'rgba(140,178,206,0)' : 'rgba(232,244,255,0)');
    surfaceCtx.fillStyle = gradient;
    surfaceCtx.beginPath();
    surfaceCtx.arc(16, 16, 16, 0, Math.PI * 2);
    surfaceCtx.fill();
    sprite = surface;

    if (H) {
      pileFill = ctx.createLinearGradient(0, H - PILE_MAX, 0, H);
      if (light) {
        pileFill.addColorStop(0, 'rgba(196,219,236,0.95)');
        pileFill.addColorStop(1, 'rgba(150,185,212,0.95)');
      } else {
        pileFill.addColorStop(0, 'rgba(246,251,255,0.92)');
        pileFill.addColorStop(1, 'rgba(206,224,240,0.92)');
      }
    }
  }

  function spawn(anywhere) {
    var z = Math.random();
    return {
      x: Math.random() * W,
      y: anywhere ? Math.random() * H : -12,
      r: 1.3 + z * 2.6,
      a: 0.35 + z * 0.55,
      fall: 14 + z * 30,
      sway: 5 + Math.random() * 9,
      sf: 0.6 + Math.random() * 0.9,
      ph: Math.random() * Math.PI * 2,
      c: 0.7 - z * 0.55,
      tau: 0.2 + z * 0.6 + Math.random() * 0.15,
      land: Math.random() < BLOCK_SHARE,
      ux: 0,
      uy: 0
    };
  }

  function pileAt(x) {
    if (!pile.length) return 0;
    var p = x / COL, i = Math.floor(p), t = p - i;
    var a = pile[Math.max(0, Math.min(pile.length - 1, i))];
    var b = pile[Math.max(0, Math.min(pile.length - 1, i + 1))];
    return a + (b - a) * t;
  }

  function addSnow(x, area) {
    var spread = 3, center = Math.round(x / COL);
    var sum = (spread + 1) * (spread + 1);
    for (var i = -spread; i <= spread; i++) {
      var column = center + i;
      if (column >= 0 && column < pile.length) {
        pile[column] = Math.min(PILE_MAX, pile[column] + area / COL * (spread + 1 - Math.abs(i)) / sum);
      }
    }
  }

  function relax() {
    for (var pass = 0; pass < 2; pass++) {
      for (var i = 0; i < pile.length - 1; i++) {
        var difference = pile[i] - pile[i + 1], movement;
        if (difference > SLOPE) {
          movement = (difference - SLOPE) * 0.5;
          pile[i] -= movement;
          pile[i + 1] += movement;
        } else if (difference < -SLOPE) {
          movement = (-difference - SLOPE) * 0.5;
          pile[i] += movement;
          pile[i + 1] -= movement;
        }
      }
    }
  }

  function shedBlock(element, x, y, dx, dy) {
    if (!enabled || !element) return;
    var surface = blockPiles.get(element);
    if (!surface) return;
    var total = 0;
    for (var i = 0; i < surface.length; i++) total += surface[i];
    if (total < 0.05) return;
    if (typeof x !== 'number' || typeof y !== 'number') {
      var rect = element.getBoundingClientRect();
      x = rect.left + BLOCK_PAD;
      y = rect.top;
      dx = dy = 0;
    }
    var step = Math.max(1, Math.floor(surface.length / 24));
    for (i = 0; i < surface.length; i++) {
      var height = surface[i];
      if (height > 0.02 && i % step === 0 && puffs.length < MAX_PUFFS) {
        puffs.push({
          x: x + i * COL,
          y: y - height,
          vx: Math.max(-220, Math.min(220, -((dx || 0) * 2.5))) + (Math.random() - 0.5) * 80,
          vy: Math.max(-40, Math.min(140, 32 - (dy || 0) * 2)) + Math.random() * 40,
          r: 1.2 + Math.random() * 1.5,
          age: 0,
          life: 0.65 + Math.random() * 0.65
        });
      }
      surface[i] = 0;
    }
  }

  function findBlocks() {
    blocks = [];
    var view = document.querySelector('.view');
    var viewRect = view && view.getBoundingClientRect();
    var list = document.querySelectorAll(BLOCKS);
    for (var i = 0; i < list.length; i++) {
      var element = list[i];
      if (!element.getClientRects().length) continue;
      var rect = element.getBoundingClientRect();
      var left = rect.left + BLOCK_PAD;
      var right = rect.right - BLOCK_PAD;
      if (right - left < COL || rect.top < 1 || rect.top > H - 20 || rect.bottom < 0) continue;
      if (viewRect && view.contains(element) && (rect.top < viewRect.top || rect.top > viewRect.bottom)) continue;
      var blockPile = blockPiles.get(element) || createBlockPile(element, right - left);
      var previous = blockPositions.get(element);
      if (previous) {
        var dx = left - previous.x, dy = rect.top - previous.y;
        if (Math.hypot(dx, dy) > 0.8) shedBlock(element, previous.x, previous.y, dx, dy);
      }
      blockPositions.set(element, { x: left, y: rect.top });
      blocks.push({ element: element, x: left, y: rect.top, pile: blockPile });
    }
  }

  function createBlockPile(element, width) {
    var pileForBlock = new Float32Array(Math.ceil(width / COL) + 1);
    blockPiles.set(element, pileForBlock);
    return pileForBlock;
  }

  function landOnBlock(flake, previousY) {
    for (var i = 0; i < blocks.length; i++) {
      var block = blocks[i];
      var column = Math.round((flake.x - block.x) / COL);
      if (column < 0 || column >= block.pile.length) continue;
      var surfaceY = block.y - block.pile[column];
      if (previousY > surfaceY || flake.y < surfaceY) continue;
      for (var spread = -2; spread <= 2; spread++) {
        var index = column + spread;
        if (index >= 0 && index < block.pile.length) {
          block.pile[index] = Math.min(BLOCK_MAX,
            block.pile[index] + flake.r * flake.r * (3 - Math.abs(spread)) / 14);
        }
      }
      return true;
    }
    return false;
  }

  function stepBlocks(dt, wx, wy) {
    var speed = Math.hypot(wx, wy);
    var blow = speed > SHAKE_MIN ? Math.min(1, (speed - SHAKE_MIN) / 1500) * 3 * dt : 0;
    blocks.forEach(function (block) {
      for (var i = 0; i < block.pile.length; i++) {
        var height = block.pile[i];
        if (height <= 0) continue;
        if (blow && Math.random() < blow * 0.3 && puffs.length < MAX_PUFFS) {
          puffs.push({
            x: block.x + i * COL,
            y: block.y - height,
            vx: -wx * 0.2,
            vy: -(30 + Math.random() * 60),
            r: 1.2 + Math.random(),
            age: 0,
            life: 0.6 + Math.random() * 0.6
          });
        }
        height = height * (1 - blow) - (MELT_BASE + height * MELT_REL) * dt;
        block.pile[i] = height > 0.02 ? height : 0;
      }
    });
  }

  function drawBlocks() {
    ctx.fillStyle = isLight() ? 'rgba(170,200,222,0.95)' : 'rgba(238,246,255,0.92)';
    blocks.forEach(function (block) {
      ctx.beginPath();
      ctx.moveTo(block.x, block.y);
      for (var i = 0; i < block.pile.length; i++) {
        ctx.lineTo(block.x + i * COL, block.y - block.pile[i]);
      }
      ctx.lineTo(block.x + (block.pile.length - 1) * COL, block.y);
      ctx.closePath();
      ctx.fill();
    });
  }

  function resize() {
    var width = window.innerWidth, height = window.innerHeight;
    if (width < 1 || height < 1) return;
    var scaleX = W ? width / W : 1, scaleY = H ? height / H : 1;
    W = width;
    H = height;
    dpr = 1;
    canvas.width = Math.round(width * dpr);
    canvas.height = Math.round(height * dpr);
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);

    flakes.forEach(function (flake) {
      flake.x *= scaleX;
      flake.y *= scaleY;
    });

    var wanted = Math.max(MIN_FLAKES, Math.min(MAX_FLAKES, Math.round(width * height / DENSITY)));
    while (flakes.length < wanted) flakes.push(spawn(true));
    if (flakes.length > wanted) flakes.length = wanted;

    var columns = Math.ceil(width / COL) + 1;
    if (columns !== pile.length) {
      var nextPile = new Float32Array(columns);
      if (pile.length) {
        for (var i = 0; i < columns; i++) {
          nextPile[i] = pile[Math.min(pile.length - 1, Math.round(i * (pile.length - 1) / Math.max(1, columns - 1)))];
        }
      }
      pile = nextPile;
    }
    refreshTheme();
  }

  function stepPuffs(dt, dx, dy) {
    for (var i = puffs.length - 1; i >= 0; i--) {
      var puff = puffs[i];
      puff.age += dt;
      puff.vy += 220 * dt;
      puff.vx *= 1 - Math.min(1, 1.5 * dt);
      puff.x += puff.vx * dt - dx * 0.8;
      puff.y += puff.vy * dt - dy * 0.8;
      if (puff.age >= puff.life || puff.y > H + 20 || puff.x < -20 || puff.x > W + 20) {
        puffs.splice(i, 1);
      }
    }
  }

  function melt(dt) {
    for (var i = 0; i < pile.length; i++) {
      var height = pile[i];
      if (height > 0) {
        height -= (MELT_BASE + height * MELT_REL) * dt;
        pile[i] = height > 0.02 ? height : 0;
      }
    }
  }

  function shake(wx, wy, dt) {
    var speed = Math.sqrt(wx * wx + wy * wy);
    if (speed <= SHAKE_MIN) return;
    var take = Math.min(1, (speed - SHAKE_MIN) / 1500) * 1.8 * dt;
    for (var i = 0; i < pile.length; i++) {
      var height = pile[i];
      if (height > 0) {
        pile[i] = height * (1 - take);
        puffBudget += height * take * COL;
      }
    }
    var remaining = 4;
    while (puffBudget >= PUFF_AREA && remaining > 0 && puffs.length < MAX_PUFFS) {
      puffBudget -= PUFF_AREA;
      remaining--;
      var x = Math.random() * W;
      puffs.push({
        x: x,
        y: H - pileAt(x) - 1,
        vx: Math.max(-350, Math.min(350, -wx * 0.25)) + (Math.random() - 0.5) * 80,
        vy: -(40 + Math.random() * 110),
        r: 1.2 + Math.random() * 1.6,
        age: 0,
        life: 0.8 + Math.random() * 0.9
      });
    }
    puffBudget = Math.min(puffBudget, PUFF_AREA * 4);
  }

  function step(dt, time) {
    var dx = pendX, dy = pendY;
    pendX = pendY = 0;
    var wx = dx / dt, wy = dy / dt;
    var margin = 12, wrapWidth = W + margin * 2;
    // обход страницы дорогой: не на каждом кадре, после прокрутки — сразу
    if (time * 1000 - blocksAt > BLOCKS_MS) { blocksAt = time * 1000; findBlocks(); }

    for (var i = 0; i < flakes.length; i++) {
      var flake = flakes[i];
      var response = 1 - Math.exp(-dt / flake.tau);
      flake.ux += (flake.c * wx - flake.ux) * response;
      flake.uy += (flake.c * wy - flake.uy) * response;
      flake.ux = Math.max(-MAX_SPEED, Math.min(MAX_SPEED, flake.ux));
      flake.uy = Math.max(-MAX_SPEED, Math.min(MAX_SPEED, flake.uy));
      var previousY = flake.y;
      flake.x += flake.ux * dt - dx + Math.sin(time * flake.sf + flake.ph) * flake.sway * dt;
      flake.y += flake.uy * dt - dy + flake.fall * dt;

      if (flake.x < -margin || flake.x > W + margin) {
        flake.x = ((flake.x + margin) % wrapWidth + wrapWidth) % wrapWidth - margin;
      }
      if (flake.y >= H - pileAt(flake.x) - flake.r * 0.3) {
        addSnow(flake.x, flake.r * flake.r * FLAKE_AREA);
        flake.x = Math.random() * W;
        flake.y = -flake.r - Math.random() * 14 - Math.max(0, -dy) * Math.random();
        flake.ux = flake.uy = 0;
        flake.land = Math.random() < BLOCK_SHARE;
      } else if (flake.land && landOnBlock(flake, previousY)) {
        flake.x = Math.random() * W;
        flake.y = -flake.r - Math.random() * 14;
        flake.ux = flake.uy = 0;
        flake.land = Math.random() < BLOCK_SHARE;
      } else if (flake.y < -margin) {
        flake.x = Math.random() * W;
        flake.y = H - pileAt(flake.x) - 4 - Math.random() * Math.max(10, dy);
      }
    }

    melt(dt);
    relax();
    shake(wx, wy, dt);
    stepPuffs(dt, dx, dy);
    stepBlocks(dt, wx, wy);
  }

  function draw() {
    ctx.clearRect(0, 0, W, H);
    for (var i = 0; i < flakes.length; i++) {
      var flake = flakes[i], size = flake.r * 3;
      ctx.globalAlpha = flake.a;
      ctx.drawImage(sprite, flake.x - size / 2, flake.y - size / 2, size, size);
    }
    for (i = 0; i < puffs.length; i++) {
      var puff = puffs[i];
      size = puff.r * 3;
      ctx.globalAlpha = 0.85 * (1 - puff.age / puff.life);
      ctx.drawImage(sprite, puff.x - size / 2, puff.y - size / 2, size, size);
    }
    ctx.globalAlpha = 1;

    var hasPile = false;
    for (i = 0; i < pile.length; i++) {
      if (pile[i] > 0.05) { hasPile = true; break; }
    }
    if (!hasPile) return;

    ctx.beginPath();
    ctx.moveTo(0, H);
    for (var j = 0; j < pile.length; j++) ctx.lineTo(j * COL, H - pile[j]);
    ctx.lineTo(W, H - pile[pile.length - 1]);
    ctx.lineTo(W, H);
    ctx.closePath();
    ctx.fillStyle = pileFill;
    ctx.fill();
    drawBlocks();
  }

  function frame(now) {
    raf = requestAnimationFrame(frame);
    if (now - lastT < FRAME_MS - 2) return;
    var dt = Math.min((now - lastT) / 1000, 0.05) || 0.016;
    lastT = now;
    if (polling) onWindowPos(window.screenX, window.screenY);
    step(dt, now / 1000);
    draw();
  }

  function start() {
    if (running || !enabled || document.hidden || !document.hasFocus()) return;
    if (!sprite) refreshTheme();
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
    cancelAnimationFrame(raf);
  }

  function setEnabled(on) {
    var was = enabled;
    enabled = !!on;
    var toggle = document.getElementById('snowSwitch');
    if (toggle) toggle.setAttribute('aria-checked', String(enabled));
    if (enabled) {
      if (!was) {
        pile = new Float32Array(pile.length);
        puffs = [];
        puffBudget = 0;
        blockPiles = new WeakMap();
        blockPositions = new WeakMap();
        blocks = [];
      }
      start();
    } else {
      pause();
      canvas.style.display = 'none';
    }
  }

  function updateSnowSeason() {
    var active = isSnowSeason(new Date());
    if (active === snowSeasonActive) return;
    snowSeasonActive = active;
    setEnabled(active && !reduceMotion);
  }

  listenTauri();
  window.addEventListener('blur', pause);
  window.addEventListener('focus', start);
  document.addEventListener('scroll', function () { blocksAt = 0; }, true);
  window.addEventListener('resize', function () { if (running) resize(); });
  document.addEventListener('visibilitychange', function () {
    if (document.hidden) pause();
    else start();
  });
  if (window.MutationObserver) {
    new MutationObserver(refreshTheme).observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['data-theme']
    });
  }
  var toggle = document.getElementById('snowSwitch');
  if (toggle) toggle.addEventListener('click', function () {
    setEnabled(!enabled);
  });

  window.BuntSnow = { setEnabled: setEnabled, isEnabled: function () { return enabled; }, shedBlock: shedBlock };
  setEnabled(snowSeasonActive && !reduceMotion);
  window.setInterval(updateSnowSeason, 1000);
  window.addEventListener('focus', updateSnowSeason);
})();
