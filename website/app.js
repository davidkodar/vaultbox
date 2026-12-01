'use strict';
const slides = [
  ['01-overview-v0.3.7.png', 'Your storage, at a glance.', 'See capacity, mounted drives and recent activity without piecing together separate tools.', 'Storage overview with capacity, live files and recent backup activity'],
  ['02-files-v0.3.7.png', 'Find your files. Keep moving.', 'Browse connected storage, filter folders, and manage files from a single interface.', 'Vaultbox file browser with folders and file-management controls'],
  ['03-backups-v0.3.7.png', 'Earlier versions, within reach.', 'Explore saved backups and choose what you want to recover.', 'Vaultbox backups view with saved recovery points and restore controls'],
  ['04-activity-v0.3.7.png', 'Know what happened.', 'Follow work in progress and review completed actions, with filters for what needs your attention.', 'Vaultbox activity view showing jobs and their outcomes'],
  ['05-connect-v0.3.7.png', 'A guided way in.', 'Choose a storage provider and follow the connection steps for that service.', 'Vaultbox guided storage-provider connection screen'],
  ['06-credentials-v0.3.7.png', 'Your credentials, protected locally.', 'Set up encrypted cloud credential storage and choose how you unlock it.', 'Vaultbox credential protection settings'],
  ['07-restore-review-v0.3.7.png', 'Review the way back.', 'Check the selected files and destination before restoring a copy and verifying it.', 'Vaultbox restore review with selected file and destination']
];
let selected = 0;
const controls = [...document.querySelectorAll('[data-slide]')];
function showSlide(index) {
  selected = (index + slides.length) % slides.length;
  const [file, title, caption, alt] = slides[selected];
  const src = `images/${file}`;
  document.getElementById('gallery-image').src = src;
  document.getElementById('gallery-image').alt = alt;
  document.getElementById('gallery-link').href = src;
  document.getElementById('gallery-title').textContent = title;
  document.getElementById('gallery-caption').textContent = caption;
  document.getElementById('gallery-count').textContent = `${selected + 1} / ${slides.length}`;
  controls.forEach((button, i) => button.setAttribute('aria-pressed', String(i === selected)));
}
controls.forEach(button => button.addEventListener('click', () => showSlide(Number(button.dataset.slide))));
document.getElementById('previous').addEventListener('click', () => showSlide(selected - 1));
document.getElementById('next').addEventListener('click', () => showSlide(selected + 1));
document.getElementById('copy-install').addEventListener('click', async () => {
  const command = document.getElementById('install-command');
  const status = document.getElementById('copy-status');
  try {
    await navigator.clipboard.writeText(command.textContent);
    status.textContent = 'Copied. Review the command, then paste it into your terminal.';
  } catch {
    const selection = window.getSelection();
    const range = document.createRange();
    range.selectNodeContents(command);
    selection.removeAllRanges();
    selection.addRange(range);
    status.textContent = 'Select and copy the highlighted command. Clipboard access is unavailable.';
  }
});

// Progressive enhancement: all instructions remain visible without JavaScript.
const walkTabs = [...document.querySelectorAll('[data-walk]')];
const walkPanels = [...document.querySelectorAll('.walk-panel')];
let walkStep = 0;
function showWalk(index, focusTab = false) {
  walkStep = Math.max(0, Math.min(index, walkPanels.length - 1));
  walkTabs.forEach((tab, i) => {
    tab.setAttribute('aria-selected', String(i === walkStep));
    tab.tabIndex = i === walkStep ? 0 : -1;
    walkPanels[i].hidden = i !== walkStep;
    walkPanels[i].setAttribute('role', 'tabpanel');
    walkPanels[i].setAttribute('aria-labelledby', tab.id);
    walkPanels[i].tabIndex = 0;
  });
  document.getElementById('walk-back').disabled = walkStep === 0;
  document.getElementById('walk-next').disabled = walkStep === walkPanels.length - 1;
  document.getElementById('walk-count').textContent = `Step ${walkStep + 1} of ${walkPanels.length}`;
  if (focusTab) walkTabs[walkStep].focus();
}
if (walkTabs.length && walkTabs.length === walkPanels.length) {
  document.querySelector('.walk-tabs').hidden = false;
  document.querySelector('.walk-actions').hidden = false;
  walkTabs.forEach((tab, index) => {
    tab.addEventListener('click', () => showWalk(index));
    tab.addEventListener('keydown', event => {
      let next;
      if (event.key === 'ArrowRight') next = (index + 1) % walkTabs.length;
      if (event.key === 'ArrowLeft') next = (index + walkTabs.length - 1) % walkTabs.length;
      if (event.key === 'Home') next = 0;
      if (event.key === 'End') next = walkTabs.length - 1;
      if (next !== undefined) { event.preventDefault(); showWalk(next, true); }
    });
  });
  document.getElementById('walk-back').addEventListener('click', () => showWalk(walkStep - 1, true));
  document.getElementById('walk-next').addEventListener('click', () => showWalk(walkStep + 1, true));
  showWalk(0);
}
