# Changelog

## 0.2.0

### Added

- Relevance ranking for name search: matches at the start of a name or a word rank above
  matches inside it, whole-name matches rank highest, shorter names and shallower paths
  win, and system, cache and build folders rank lower. `Order::Index` keeps the previous
  behaviour.
- `History`: open history with frecency (how often and how recently a path was opened).
  It adds a bonus to relevance through `Index::search_where` and lists the most used paths.
- `Index::search_where`: ranked search with a filter applied to the best candidates,
  for example to show only what a user may see.
- `AccessChecker`: tells whether a user may list a directory and therefore see the files
  in it. Works for the current user or for an impersonated client of a service, with a
  per-directory cache.
- Installed applications: Start menu shortcuts with their folders (`scan_shortcuts`,
  `start_menu_roots`), packaged Microsoft Store apps (`packaged_apps`), both together
  (`installed_apps`) and ranked search over them (`search_apps`).
- Recently opened files from the Windows Recent folder (`recent_files`, `recent_in`).
- `Order::Newest`: most recently modified first. Entries in system, cache and build
  folders, hidden folders and dot files count as older by a month per marker, so tool
  state does not push documents out. In this order an empty query matches every entry.
- `Hit::recency`: the sort key of `Order::Newest`, for merging several such searches.

### Changed

- `Hit` has a `score` field and no longer implements `Eq`.
- `Query` has an `order` field, relevance by default.

## 0.1.0

First release: name index from the NTFS MFT or a directory walk, USN journal and file
system watchers, full-text search, text extraction from PDF and Office files, OCR,
semantic and hybrid search, content search without an index.
