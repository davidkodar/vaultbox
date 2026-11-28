'use strict';
const slides = [
  ['01-overview.png', 'Your storage, at a glance.', 'See capacity, mounted drives and recent activity without piecing together separate tools.', 'Storage overview with capacity, live files and recent backup activity'],
  ['02-files.png', 'Find your files. Keep moving.', 'Browse connected storage, filter folders, and manage files from a single interface.', 'Vaultbox file browser with folders and file-management controls'],
  ['03-backups.png', 'Earlier versions, within reach.', 'Explore saved backups and choose what you want to recover.', 'Vaultbox backups view with saved recovery points and restore controls'],
  ['04-activity.png', 'Know what happened.', 'Follow work in progress and review completed actions, with filters for what needs your attention.', 'Vaultbox activity view showing jobs and their outcomes'],
  ['05-connect.png', 'A guided way in.', 'Choose a storage provider and follow the connection steps for that service.', 'Vaultbox guided storage-provider connection screen'],
  ['06-credentials.png', 'Your credentials, protected locally.', 'Set up encrypted cloud credential storage and choose how you unlock it.', 'Vaultbox credential protection settings']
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
