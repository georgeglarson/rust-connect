// Starts the page at /docs, in place of the script Swagger UI brings. A
// browser opens a page without the API key, so this gets the description of
// the API with the key the web page keeps, or asks for it.
window.onload = async function () {
  const KEPT = 'rust_connect_api_key';
  const root = document.getElementById('swagger-ui');

  // A browser can be set to keep nothing. The key is asked for each time then.
  function keptKey() {
    try {
      return localStorage.getItem(KEPT);
    } catch {
      return null;
    }
  }

  function keep(key) {
    try {
      localStorage.setItem(KEPT, key);
    } catch { /* it is asked for again next time */ }
  }

  function say(text) {
    const line = document.createElement('p');
    line.textContent = text;
    root.replaceChildren(line);
    root.style = 'padding: 1em 2em; font-family: sans-serif';
  }

  function ask(why) {
    say(why);
    const form = document.createElement('form');
    const input = document.createElement('input');
    input.type = 'password';
    input.ariaLabel = 'API key';
    const button = document.createElement('button');
    button.textContent = 'Open';
    form.append(input, button);
    form.addEventListener('submit', async (event) => {
      event.preventDefault();
      // One at a time: every answer puts something else in its place.
      button.disabled = true;
      await open(input.value.trim());
    });
    root.append(form);
    input.focus();
  }

  function show(spec, key) {
    window.ui = SwaggerUIBundle({
      spec,
      dom_id: '#swagger-ui',
      deepLinking: true,
      presets: [SwaggerUIBundle.presets.apis, SwaggerUIStandalonePreset],
      // "Try it out" has the key too, but only for this daemon. One given
      // with "Authorize" would be sent next to it.
      requestInterceptor: (request) => {
        if (new URL(request.url, location.href).origin === location.origin) {
          for (const name of Object.keys(request.headers)) {
            if (name.toLowerCase() === 'x-api-key') delete request.headers[name];
          }
          request.headers['X-API-Key'] = key;
        }
        return request;
      },
    });
  }

  async function open(key) {
    let answer, spec;
    try {
      answer = await fetch('/api-docs/openapi.json', { headers: { 'X-API-Key': key } });
      if (answer.ok) spec = await answer.json();
    } catch {
      say('Rust Connect does not answer. Is it running?');
      return;
    }
    if (answer.status === 401) {
      ask('That is not the key. It is in the file api_key of the data directory.');
      return;
    }
    if (!answer.ok) {
      say(`Rust Connect answered with an error (${answer.status}).`);
      return;
    }
    keep(key);
    root.replaceChildren();
    root.style = '';
    show(spec, key);
  }

  const kept = keptKey();
  if (kept) await open(kept);
  else ask('The API key, please. It is in the file api_key of the data directory.');
};
