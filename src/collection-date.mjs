// Legacy SQLite values are UTC without an explicit time-zone suffix.
// Newer ISO values may already have a zone: never append a second "Z".
function storedDate(value) {
  const input = value.replace(' ', 'T');
  const zoned = /(?:Z|[+-]\d{2}:?\d{2})$/i.test(input);
  return new Date(zoned ? input : input + 'Z');
}
export function noteTime(value) {
  const date = storedDate(value);
  return Number.isNaN(date.getTime()) ? value : date.toLocaleString();
}
export function collectionDate(value) {
  const date = storedDate(value);
  if (Number.isNaN(date.getTime())) return value;
  return `${date.getFullYear()}-${String(date.getMonth() + 1).padStart(2, '0')}-${String(date.getDate()).padStart(2, '0')}`;
}
