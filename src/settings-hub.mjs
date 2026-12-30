// A single discoverable settings entry, with the existing domain-specific
// dialogs kept independent. Only navigation initiated in the hub returns to it.
export function initSettingsHub(document) {
  const hub = document.querySelector('#settings-hub');
  const launch = document.querySelector('#open-settings');
  let returning = null;
  launch.addEventListener('click', () => {
    if (!hub.open) {
      hub.showModal();
      hub.querySelector('.settings-hub-content').scrollTop = 0;
    }
  });
  document.querySelector('#close-settings').addEventListener('click', () => hub.close());

  for (const card of hub.querySelectorAll('[data-settings-target]')) {
    const dialog = document.getElementById(card.dataset.settingsTarget);
    // Capture phase runs before the existing command-specific click handler.
    card.addEventListener('click', () => {
      if (!hub.open) return;
      returning = { dialog, card };
      hub.close();
    }, true);
    dialog.addEventListener('close', () => {
      if (returning?.dialog !== dialog) return;
      returning = null;
      if (!hub.open && !document.querySelector('dialog[open]')) {
        hub.showModal();
        card.focus();
      }
    });
  }
}
