(function () {
  var handler = window.webkit && window.webkit.messageHandlers && window.webkit.messageHandlers.rt;
  if (!handler) return;
  function post(kind, message) {
    try { handler.postMessage({ kind: kind, message: String(message) }); } catch (e) {}
  }
  window.addEventListener('error', function (e) {
    if (e.target && e.target !== window) {
      post('error', 'could not load ' + (e.target.src || e.target.href || e.target.tagName));
      return;
    }
    var where = (e.filename || '').split('/').pop();
    post('error', e.message + (where ? ' (' + where + ':' + e.lineno + ':' + e.colno + ')' : ''));
  }, true);
  window.addEventListener('unhandledrejection', function (e) {
    var r = e.reason;
    post('error', 'unhandled rejection: ' + ((r && (r.stack || r.message)) || r));
  });
  var consoleError = console.error;
  console.error = function () {
    post('console', Array.prototype.slice.call(arguments).join(' '));
    return consoleError.apply(console, arguments);
  };
  window.addEventListener('load', function () { post('load', location.pathname); });
})();
