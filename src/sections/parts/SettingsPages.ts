// The Settings pages, shared with the command palette so both search the same words.

export type SettingsPageId = 'general' | 'appearance' | 'terminal' | 'keyboard' | 'security' | 'transfers' | 'notifications' | 'data' | 'about';

export const SETTINGS_PAGES: { id: SettingsPageId; label: string; icon: string; sub: string; keywords: string }[] = [
  { id: 'general', label: 'General', icon: 'gear', sub: 'This device and language', keywords: 'device name language sidebar compact profile profiles vault work personal switch' },
  { id: 'appearance', label: 'Appearance', icon: 'palette', sub: 'Accent color and light or dark', keywords: 'theme accent color red dark light system motion animation reduce' },
  { id: 'terminal', label: 'Terminal', icon: 'term', sub: 'Font, cursor and highlight rules', keywords: 'font size line height cursor blink scrollback copy select bell renderer webgl ligatures highlight regex' },
  { id: 'keyboard', label: 'Keyboard', icon: 'keyboard', sub: 'Every shortcut can be changed', keywords: 'shortcuts keybindings keys hotkeys' },
  { id: 'security', label: 'Security & privacy', icon: 'shield', sub: 'Safe defaults; risky options are off', keywords: 'lock vault master password recovery key forgot host key legacy agent forwarding paste clipboard osc 52 links telemetry crash updates post-quantum' },
  { id: 'transfers', label: 'Transfers', icon: 'swap', sub: 'Parallel files, checksums and limits', keywords: 'sftp parallel checksum conflict overwrite bandwidth limit awake exclude' },
  { id: 'notifications', label: 'Notifications', icon: 'bell', sub: 'What tells you when you are elsewhere', keywords: 'notify alerts transfer disconnect agent command' },
  { id: 'data', label: 'Data', icon: 'archive', sub: 'Export, import and backups', keywords: 'export import backup restore folder json csv' },
  { id: 'about', label: 'About', icon: 'info', sub: 'Version, license and privacy', keywords: 'version license privacy' },
];
