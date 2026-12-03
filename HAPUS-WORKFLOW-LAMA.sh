#!/bin/sh
# Jalankan di folder repo setelah menyalin file-file di zip ini.
git rm -q .github/workflows/ci.yml .github/workflows/ja-compare.yml .github/workflows/ja-dict.yml \
  .github/workflows/mac.yml .github/workflows/metrics.yml .github/workflows/pages.yml \
  .github/workflows/store.yml .github/workflows/ytdlp-pin.yml
echo "Workflow lama dihapus. Tinggal: git add -A && git commit && git push"
