<script lang="ts">
  let { size = 22 }: { size?: number } = $props();
</script>

<svg width={size} height={size} viewBox="0 0 32 32" aria-hidden="true">
  <path d="M2 10h28a14 14 0 0 1-28 0z" fill="#2fae66" />
  <path d="M4.3 10h23.4a11.7 11.7 0 0 1-23.4 0z" fill="#eaf6ec" />
  <path d="M5.8 10h20.4a10.2 10.2 0 0 1-20.4 0z" style="fill: var(--accent)" />
  <ellipse cx="11" cy="13.6" rx=".95" ry="1.5" fill="#1b1012" transform="rotate(-18 11 13.6)" />
  <ellipse cx="16" cy="15.6" rx=".95" ry="1.5" fill="#1b1012" />
  <ellipse cx="21" cy="13.6" rx=".95" ry="1.5" fill="#1b1012" transform="rotate(18 21 13.6)" />
  <ellipse cx="13.4" cy="18.4" rx=".85" ry="1.3" fill="#1b1012" transform="rotate(-10 13.4 18.4)" />
  <ellipse cx="18.6" cy="18.4" rx=".85" ry="1.3" fill="#1b1012" transform="rotate(10 18.6 18.4)" />
</svg>
