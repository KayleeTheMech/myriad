// Keeps "Ranking" choices that change nothing out of the search URL. Without this script the URL
// carries every filter's choice and the search is the same.

const radios = () => document.querySelectorAll('.ranking input[type="radio"]');

document.addEventListener('submit', () => {
  const checked = [...radios()].filter((radio) => radio.checked);
  const defaultOf = (radio) => radio.closest('fieldset').dataset.default;
  const unchanged = checked.every((radio) => radio.value === defaultOf(radio));
  // With any change, the engine takes exactly the named filters, so a changed default stays.
  const redundant = checked.filter(
    (radio) => unchanged || (radio.value === 'none' && defaultOf(radio) === 'none'),
  );
  for (const radio of redundant) {
    radio.disabled = true;
  }
});

// A page restored by the back button keeps the disabled state.
window.addEventListener('pageshow', () => {
  for (const radio of radios()) {
    radio.disabled = false;
  }
});
