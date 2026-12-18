// Routes live in the hash — #/<view>[/<id>]?<params> — so every screen,
// filter and open panel is a link you can share, bookmark or go back to.

const ROUTE_EVENT = 'memscribe:route';

export const currentRoute = () => {
  const hash = location.hash.replace(/^#\/?/, '');
  const [path, query = ''] = hash.split('?');
  const [view, ...rest] = path.split('/').filter(Boolean);
  return {
    view: view || 'overview',
    id: rest.length ? decodeURIComponent(rest.join('/')) : null,
    params: new URLSearchParams(query),
  };
};

const entriesOf = (params) => (params instanceof URLSearchParams ? [...params.entries()] : Object.entries(params));

export const hrefFor = (view, { id = null, params = {} } = {}) => {
  let href = view === 'overview' ? '#/' : `#/${view}`;
  if (id) href += `/${encodeURIComponent(id)}`;
  const query = new URLSearchParams();
  for (const [key, value] of entriesOf(params)) {
    if (value !== null && value !== undefined && value !== '') query.set(key, value);
  }
  const suffix = query.toString();
  return suffix ? `${href}?${suffix}` : href;
};

export const withParams = (changes) => {
  const route = currentRoute();
  const params = new URLSearchParams(route.params);
  for (const [key, value] of Object.entries(changes)) {
    if (value === null || value === undefined || value === '') params.delete(key);
    else params.set(key, value);
  }
  return hrefFor(route.view, { id: route.id, params });
};

export const navigate = (href, { replace = false } = {}) => {
  if (href === (location.hash || '#/')) return;
  if (replace) {
    history.replaceState(null, '', href);
    window.dispatchEvent(new Event(ROUTE_EVENT));
  } else {
    location.hash = href;
  }
};

export const updateParams = (changes, options) => navigate(withParams(changes), options);

export const onRouteChange = (listener) => {
  window.addEventListener('hashchange', listener);
  window.addEventListener(ROUTE_EVENT, listener);
};
