export function toggleTag(selected, tag) {
  const key = tag.toLowerCase();
  return selected.some((value) => value.toLowerCase() === key)
    ? selected.filter((value) => value.toLowerCase() !== key)
    : [...selected, tag];
}

export function matchesLibraryView(item, view, selectedTags) {
  if (!selectedTags.every((tag) => item.tags.some((value) => value.toLowerCase() === tag.toLowerCase()))) return false;
  switch (view) {
    case 'unread': return !item.archived && !item.inspiration;
    case 'liked': return item.liked && !item.archived;
    case 'archive': return item.archived;
    case 'notes': return item.note_count > 0 || !!item.inspiration;
    default: return false;
  }
}

// Text clips and reader notes share the tag namespace,
// but each has its own tag bindings.
/**
 * @template {{id: string | number, inspiration?: object, tags?: string[]}} T
 * @template {{item_id: string | number, tags?: string[], body?: string, anchor_text?: string}} N
 * @param {T[]} items
 * @param {N[]} notes
 * @param {string[]} selectedTags
 * @param {boolean} uncategorized
 * @param {string} query
 * @param {Set<string | number>} matchedItemIds
 * @returns {{item: T, standalone: boolean, entries: N[]}[]}
 */
export function inspirationGroups(items, notes, selectedTags = [], uncategorized = false, query = '', matchedItemIds = new Set()) {
  const matchesTags = (tags = []) => (!uncategorized || tags.length === 0)
    && selectedTags.every(tag => tags.some(value => value.toLowerCase() === tag.toLowerCase()));
  const terms = query.toLowerCase().split(/\s+/).filter(Boolean);
  /** @type {{item: T, standalone: boolean, entries: N[]}[]} */
  const result = [];
  /** @type {Map<number, N[]>} */
  const byItem = new Map();
  for (const note of notes) {
    if (!byItem.has(note.item_id)) byItem.set(note.item_id, []);
    byItem.get(note.item_id).push(note);
  }
  for (const item of items) {
    const parentMatches = !terms.length || matchedItemIds.has(item.id);
    const standalone = !!item.inspiration && matchesTags(item.tags) && parentMatches;
    const entries = (byItem.get(item.id) || []).filter(note => {
      const text = [note.body, note.anchor_text, ...(note.tags || [])].join(' ').toLowerCase();
      return matchesTags(note.tags) && (parentMatches || terms.every(term => text.includes(term)));
    });
    if (standalone || entries.length) result.push({ item, standalone, entries });
  }
  return result;
}

/**
 * An article can contribute multiple notes written on different days.
 * @template {{id: string | number, created_at?: string}} T
 * @template {{id: string | number, created_at?: string}} N
 * @param {{item: T, standalone: boolean, entries: N[]}[]} groups
 * @param {string} order
 * @returns {{item: T, note: N | null, id: string | number, created_at?: string}[]}
 */
export function inspirationRows(groups, order) {
  const rows = [];
  for (const { item, standalone, entries } of groups) {
    if (standalone) rows.push({ item, note: null, id: item.id, created_at: item.created_at });
    for (const note of entries) rows.push({ item, note, id: note.id, created_at: note.created_at });
  }
  return sortLibraryResults(rows, order);
}

export function countTagItems(items, view, tag) {
  return items.filter((item) => matchesLibraryView(item, view, [tag])).length;
}

export function sortLibraryResults(items, order) {
  // Filtering preserves the BM25 order supplied by SQLite.
  if (order === 'relevance') return items;
  return items.sort((a, b) => {
    // Match SQLite's tie-break order for canonical UUIDs.
    const delta = (a.created_at || '').localeCompare(b.created_at || '') ||
      (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);
    return order === 'newest' ? -delta : delta;
  });
}

export function matchPattern(query) {
  const terms = query.split(/\s+/).filter(Boolean).sort((a, b) => b.length - a.length);
  if (!terms.length) return null;
  const literals = terms.map((term) => term.replace(/[.*+?^$(){}|[\]\\]/g, '\\$&'));
  return new RegExp('(' + literals.join('|') + ')', 'gi');
}

/**
 * Compute sidebar metadata in one linear pass, rather than filtering and
 * sorting the entire library for every tag comparison. Date ordering retains
 * the original distinction between first use and most recent use.
 * @param {string[]} tags
 * @param {Array<{tags: string[], created_at?: string, archived?: boolean, liked?: boolean, inspiration?: object, note_count?: number}>} items
 * @param {string} view
 * @param {Array<{item: {tags?: string[], created_at?: string}, standalone: boolean, entries: Array<{tags?: string[], created_at?: string}>}>} groups
 * @param {string} order
 * @returns {Array<{name: string, count: number, first: string, last: string}>}
 */
export function tagCatalog(tags, items, view, groups = [], order = 'name') {
  const index = new Map();
  const accumulate = (entry, counted) => {
    const keys = new Set((entry.tags || []).map(tag => tag.toLowerCase()));
    const date = entry.created_at || '';
    for (const key of keys) {
      let stats = index.get(key);
      if (!stats) {
        stats = { count: 0, first: date, last: date };
        index.set(key, stats);
      } else {
        if (date < stats.first) stats.first = date;
        if (date > stats.last) stats.last = date;
      }
      if (counted) stats.count++;
    }
  };
  if (view === 'notes') {
    for (const { item, standalone, entries } of groups) {
      if (standalone) accumulate(item, true);
      for (const note of entries) accumulate(note, true);
    }
  } else {
    for (const item of items) accumulate(item, matchesLibraryView(item, view, []));
  }
  const rows = tags.map(name => ({
    name, ...(index.get(name.toLowerCase()) || { count: 0, first: '', last: '' }),
  }));
  return rows.sort((a, b) => {
    const fallback = () => a.name.localeCompare(b.name);
    if (order === 'count') return b.count - a.count || fallback();
    if (order === 'oldest') return a.first.localeCompare(b.first) || fallback();
    if (order === 'newest') return b.first.localeCompare(a.first) || fallback();
    if (order === 'recent') return b.last.localeCompare(a.last) || fallback();
    return a.name.localeCompare(b.name, undefined, { sensitivity: 'base' });
  });
}
