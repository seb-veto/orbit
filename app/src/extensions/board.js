// The Board: Duet's tasks in five columns. Titles and lines come from files any
// program could have written, so they go in as text. A button names a link only
// by its card and its kind: the browser looks the address up itself.
const columns = document.getElementById('columns');
const synced = document.getElementById('synced');
const hint = document.getElementById('hint');
const error = document.getElementById('error');
// How often the browser is asked to read the board again, while it shows.
const POLL = 5000;
const COLUMNS = [
  ['queued', 'Queued'],
  ['working', 'Working'],
  ['needs-you', 'Needs you'],
  ['review', 'Review'],
  ['done', 'Done'],
];
const NAMED = { linear: 'Linear', pr: 'PR', duet: 'Duet' };
// The cards as last drawn, to draw again only when they change: drawing
// throws away whatever button has focus.
let drawn = '';
// When the sync last wrote the board, by this page's clock.
let syncedAt = null;

const open = (id, which) => orbit.send('open', { card_id: id, which });

const syncedText = () => {
  if (syncedAt === null) return 'Not synced yet';
  const minutes = Math.floor((Date.now() - syncedAt) / 60000);
  if (minutes < 1) return 'Synced just now';
  if (minutes < 60) return `Synced ${minutes} min ago`;
  const hours = Math.floor(minutes / 60);
  if (hours < 48) return `Synced ${hours} h ago`;
  return `Synced ${Math.floor(hours / 24)} days ago`;
};

// A due day is `YYYY-MM-DD`, a day where the person is, not a time in UTC.
const today = () => {
  const now = new Date();
  const pad = (number) => String(number).padStart(2, '0');
  return `${now.getFullYear()}-${pad(now.getMonth() + 1)}-${pad(now.getDate())}`;
};

const dueTag = (due) => {
  const [year, month, day] = due.split('-').map(Number);
  const date = new Date(year, month - 1, day);
  const text = `Due ${date.toLocaleDateString(undefined, { month: 'short', day: 'numeric' })}`;
  return orbit.node('span', due < today() ? 'tag late' : 'tag', text);
};

const linkLabel = (kind, pages) => {
  if (NAMED[kind]) return NAMED[kind];
  const index = Number(kind.slice('page'.length));
  return pages > 1 ? `Page ${index + 1}` : 'Page';
};

const card = (item) => {
  const node = orbit.node('article', 'task');
  // Only a card with somewhere to go is a button.
  const body = orbit.node(item.main ? 'button' : 'div', 'body');
  if (item.main) body.onclick = () => open(item.id, 'main');
  body.append(orbit.node('span', 'title', item.title));
  if (item.line) body.append(orbit.node('span', item.asks ? 'line asks' : 'line', item.line));
  node.append(body);

  const tags = [];
  if (item.waiting) tags.push(orbit.node('span', 'tag', 'Waiting'));
  if (item.failed) tags.push(orbit.node('span', 'tag failed', 'Failed'));
  if (item.project) tags.push(orbit.node('span', 'tag', item.project));
  if (item.due) tags.push(dueTag(item.due));
  if (tags.length) {
    const row = orbit.node('div', 'tags');
    row.append(...tags);
    node.append(row);
  }

  const pages = item.links.filter((kind) => kind.startsWith('page')).length;
  if (item.links.length) {
    const row = orbit.node('div', 'links');
    row.append(...item.links.map((kind) => {
      const button = orbit.node('button', '', linkLabel(kind, pages));
      button.onclick = () => open(item.id, kind);
      return button;
    }));
    node.append(row);
  }
  return node;
};

const draw = (cards) => {
  columns.replaceChildren(...COLUMNS.map(([key, name]) => {
    const mine = cards.filter((item) => item.column === key);
    const column = orbit.node('section', 'column');
    column.setAttribute('aria-label', name);
    const heading = orbit.node('h2', 'group');
    heading.append(orbit.node('span', '', name), orbit.node('span', 'count', String(mine.length)));
    const list = orbit.node('div', 'cards');
    if (mine.length) list.append(...mine.map(card));
    else list.append(orbit.node('p', 'none', 'Nothing here'));
    column.append(heading, list);
    return column;
  }));
};

orbit.listen((state) => {
  if (!Array.isArray(state.cards)) return;
  const ago = Number.isFinite(state.syncedAgo) ? Math.max(0, state.syncedAgo) : null;
  syncedAt = ago === null ? null : Date.now() - ago * 1000;
  synced.textContent = syncedText();
  hint.hidden = syncedAt !== null;
  // No board yet is what the hint is for; anything else wrong is said.
  error.hidden = !state.error || state.missing;
  error.textContent = state.error || '';
  const next = JSON.stringify(state.cards);
  if (next !== drawn) {
    drawn = next;
    draw(state.cards);
  }
});

const read = () => {
  if (!document.hidden) orbit.send('read');
};
setInterval(read, POLL);
document.addEventListener('visibilitychange', read);
draw([]);
read();
