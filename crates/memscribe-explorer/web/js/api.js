// The explorer's read-only JSON API.

const get = async (endpoint, params = {}) => {
  const query = new URLSearchParams();
  for (const [key, value] of Object.entries(params)) {
    if (value !== undefined && value !== null && value !== '') query.set(key, value);
  }
  const suffix = query.toString();
  const response = await fetch(`/api/${endpoint}${suffix ? `?${suffix}` : ''}`, {
    headers: { Accept: 'application/json' },
  });
  const body = await response.json().catch(() => ({}));
  if (!response.ok) throw new Error(body.error ?? `The explorer answered ${response.status}.`);
  return body;
};

export const api = {
  overview: () => get('overview'),
  version: () => get('version'),
  decisions: (params) => get('decisions', params),
  decision: (id) => get('decision', { id }),
  conversations: (params) => get('conversations', params),
  conversation: (id) => get('conversation', { id }),
  episodes: (params) => get('episodes', params),
  episode: (id) => get('episode', { id }),
  files: (params) => get('files', params),
  sessions: (params) => get('sessions', params),
  session: (id) => get('session', { id }),
  search: (q) => get('search', { q }),
};
