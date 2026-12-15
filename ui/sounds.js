/* Звуки интерфейса: поддерживается только формат .opus. */
(function () {
  'use strict';

  var tracks = Object.create(null);
  var enabled = true;
  var volume = 0.35;

  function isOpusSource(src) {
    return typeof src === 'string' && /\.opus(?:$|[?#])/i.test(src.trim());
  }

  function requireOpus(src) {
    if (!isOpusSource(src)) {
      throw new TypeError('Поддерживаются только звуковые файлы .opus');
    }
  }

  function register(name, src) {
    requireOpus(src);
    if (typeof name !== 'string' || !name) throw new TypeError('Имя звука не задано');
    var audio = new Audio();
    audio.preload = 'auto';
    audio.src = src;
    tracks[name] = audio;
    return audio;
  }

  function play(name) {
    if (!enabled || !tracks[name]) return Promise.resolve(false);
    var audio = tracks[name].cloneNode();
    audio.volume = volume;
    var result = audio.play();
    return result && typeof result.then === 'function'
      ? result.then(function () { return true; }).catch(function () { return false; })
      : Promise.resolve(true);
  }

  function setEnabled(on) {
    enabled = !!on;
  }

  function setVolume(value) {
    volume = Math.max(0, Math.min(1, Number(value) || 0));
  }

  register('click', 'sounds/tap2.opus');

  function bindDataAttributes(root) {
    var host = root || document;
    host.addEventListener('click', function (event) {
      var target = event.target.closest && event.target.closest('[data-sound-click]');
      if (target) {
        play(target.getAttribute('data-sound-click'));
        return;
      }
      target = event.target.closest && event.target.closest(
        'button, a, input, select, summary, [role="button"], [role="checkbox"], [role="tab"]'
      );
      if (target) play('click');
    });
    host.addEventListener('pointerover', function (event) {
      var target = event.target.closest && event.target.closest('[data-sound-hover]');
      if (!target || (event.relatedTarget && target.contains(event.relatedTarget))) return;
      play(target.getAttribute('data-sound-hover'));
    });
  }

  bindDataAttributes(document);
  window.BuntSounds = {
    isOpusSource: isOpusSource,
    register: register,
    play: play,
    setEnabled: setEnabled,
    setVolume: setVolume,
    isEnabled: function () { return enabled; },
    getVolume: function () { return volume; }
  };
  if (typeof window.__buntApplySoundSettings === 'function') window.__buntApplySoundSettings();
  window.dispatchEvent(new Event('bunt-sounds-ready'));
})();
