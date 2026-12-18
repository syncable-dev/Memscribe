// Markup built from tagged templates. Every interpolated value is escaped
// unless it is already SafeHtml, so captured transcript text can never inject
// markup into the page.

const ESCAPES = { '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' };

export class SafeHtml {
  constructor(markup) {
    this.markup = markup;
  }

  toString() {
    return this.markup;
  }
}

export const escapeHtml = (value) => String(value).replace(/[&<>"']/g, (c) => ESCAPES[c]);

export const raw = (markup) => new SafeHtml(markup);

const render = (value) => {
  if (value === null || value === undefined || value === false) return '';
  if (value instanceof SafeHtml) return value.markup;
  if (Array.isArray(value)) return value.map(render).join('');
  return escapeHtml(value);
};

export const html = (strings, ...values) =>
  raw(strings.reduce((markup, piece, i) => markup + piece + (i < values.length ? render(values[i]) : ''), ''));

export const setHtml = (element, fragment) => {
  element.innerHTML = render(fragment);
};

export const appendHtml = (element, fragment) => {
  element.insertAdjacentHTML('beforeend', render(fragment));
};
