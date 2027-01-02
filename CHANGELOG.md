# Changelog

All notable changes to this project will be documented in this file.

## [Unreleased]

## [0.54.2] - 2027-01-02

### Fixed

- *(tests)* Bound the read-stream handover tests and read whole log lines (#656) ([804d1ed](https://github.com/scbrown/seeds/commit/804d1edaf1d7f7641e6dce192bd47c7d894325b0))

### Perf

- *(read-stream)* Keep what the reader holds across a commit (#654) ([9265481](https://github.com/scbrown/seeds/commit/92654812e22ecd62b9e37713c30d7d5c81aa9c0a))

## [0.54.1] - 2026-12-31

### CI/CD

- Cache the pinned Quipu archive for the two-agent acceptance (#645) ([b318c3e](https://github.com/scbrown/seeds/commit/b318c3ec8ab0296eec377f4dd4fcf08b5eb469cd))

## [0.54.0] - 2026-12-31

### Added

- *(read-stream)* One owner per socket and a handover option (#646) ([a6743fa](https://github.com/scbrown/seeds/commit/a6743fa6faaf766423b72f0c2d4b5694cf31358f))

## [0.53.0] - 2026-12-31

### Fixed

- *(doctor)* Check a remote ledger without reading the whole board (#649) ([1e435ce](https://github.com/scbrown/seeds/commit/1e435cec62f4623fad48bf0ab6eed6aa9fc5eeda))

## [0.52.0] - 2026-12-31

### Perf

- *(ready)* Read only the parent links a page's candidates need (#647) ([a8ddea9](https://github.com/scbrown/seeds/commit/a8ddea96298c38f692a8ff49911612c24b0e5920))

## [0.51.5] - 2026-12-30

### Fixed

- *(remote)* Register the empty ephemeral graph with a new project (#642) ([8de7f84](https://github.com/scbrown/seeds/commit/8de7f843f163d960b783c51fc05f35a7d710c356))

### Testing

- *(ready)* Check shared dependents reorder after a priority edit (#639) ([2d36e65](https://github.com/scbrown/seeds/commit/2d36e652a1429fd62036e39d73b73d070213abf1))
- *(ready)* Measure unlimited reads across board changes (#640) ([8d463b5](https://github.com/scbrown/seeds/commit/8d463b5854e5fb01bb885e2f576a7eadf88ebd53))
- *(hauls)* Keep bound order when member ranks cross after binding (#641) ([22598c5](https://github.com/scbrown/seeds/commit/22598c56b6f4594eb6e4d34af5925407fac986d6))

### Perf

- *(intake)* Filter recent closures before joining item metadata (#644) ([01c68b6](https://github.com/scbrown/seeds/commit/01c68b6511a62ff6facd1e641e568d54bf9389d1))

## [0.51.4] - 2026-12-30

### Documentation

- *(read-stream)* Distinguish ready timeouts from proof refusals (#629) ([542ab90](https://github.com/scbrown/seeds/commit/542ab909ac7d88cc510851e3838c8460f848fb89))
- *(haul)* Check member status and readiness after a yield (#632) ([7f7eafd](https://github.com/scbrown/seeds/commit/7f7eafdd9d19a0ac480f66334dc69005616f3441))

### Testing

- *(ready)* Verify row multiplicity across shared prerequisites (#621) ([2674eac](https://github.com/scbrown/seeds/commit/2674eac91518a224aff28268907d8fbc587b5ee1))
- *(ready)* Verify shared scans across alternating priority filters (#622) ([2b92e2e](https://github.com/scbrown/seeds/commit/2b92e2eecb7474cb005e80ea1fc78fd1bbff96e7))
- *(projection)* Require fresh proof after replaying two edits on restart (#624) ([7b4134d](https://github.com/scbrown/seeds/commit/7b4134d98c05196e3489c0decdaa9897e8ac92bb))
- *(storage)* Verify read memo isolation across graphs on one database (#625) ([7619652](https://github.com/scbrown/seeds/commit/761965253fc910b845d666d8dbf785e9cce2707a))
- *(show)* Compare mixed and reversed reads after adding a comment (#626) ([15350bb](https://github.com/scbrown/seeds/commit/15350bbec255bafaf88ed8516dc92035710217dd))
- *(stream)* Cover restart during a multipart edit (#627) ([f4071a5](https://github.com/scbrown/seeds/commit/f4071a5ec4654f76b8070ebee0761b7ac23902ba))
- *(ready)* Cover two tasks sharing a foreign condition (#628) ([176f505](https://github.com/scbrown/seeds/commit/176f5051f6407ecc39babe16303174c09f65a0de))
- *(cli)* Cover yield recovery and rebinding of unfinished work (#630) ([994a987](https://github.com/scbrown/seeds/commit/994a987e445dd0d55552685dcfdee97bb4cb1628))
- *(hauls)* Keep ready groups intact across blockers, filters and page limits (#631) ([b5b212b](https://github.com/scbrown/seeds/commit/b5b212b075169e5c04707d7892d1fe3e455a3b7b))
- *(ready)* Measure unlimited cold and warm JSON reads on synthetic boards (#633) ([6fa191b](https://github.com/scbrown/seeds/commit/6fa191bf7d63f88029f7a33792afa1da3823fae1))
- *(reader)* Verify independent proof and transport refusal windows (#634) ([e60b1c9](https://github.com/scbrown/seeds/commit/e60b1c92502633670cc3c8a9b692841d0df18763))
- *(cli)* Verify explicit Claude haul estimates and budget refusal (#635) ([3c590c4](https://github.com/scbrown/seeds/commit/3c590c4843b48ca37359dff7095dc9f55de518fd))
- *(read-stream)* Cover split slow phases and per-category span limits (#638) ([d57b80c](https://github.com/scbrown/seeds/commit/d57b80cdd96b8425944e158001468b53ca889cc5))
- *(reader)* Check freshness histograms for mixed reads around five seconds (#637) ([ca08aa9](https://github.com/scbrown/seeds/commit/ca08aa9753d3a5393ded2beeb367145a89589d03))

## [0.51.3] - 2026-12-30

### Documentation

- *(ready)* Explain when timed gates return work to the list (#615) ([d415ef1](https://github.com/scbrown/seeds/commit/d415ef198ce5b2d953baa9800f765bccf7df3232))

### Testing

- *(reader)* Require renewed proof before serving warm ready rows (#612) ([1b38788](https://github.com/scbrown/seeds/commit/1b38788fccbbf2be46b42c18a2de173da8aaffd9))
- *(ready)* Recheck timed gates on a warm index in both time directions (#613) ([e57644a](https://github.com/scbrown/seeds/commit/e57644a9f0ed95bd9b5b84d8e686112f630aab20))
- *(list)* Cover deferral date selection before pagination (#617) ([84a8cc1](https://github.com/scbrown/seeds/commit/84a8cc1b5991667499eb7c10533e4dac8bd1f47a))
- *(snapshot)* Verify successful refresh clears failures across restart (#616) ([bfb25ab](https://github.com/scbrown/seeds/commit/bfb25ab5d3285630e3afdb1a0749880067787f54))
- *(reader)* Compare filtered list pages across proof expiry and renewal (#618) ([fc93aa5](https://github.com/scbrown/seeds/commit/fc93aa55cb6e416bf9e8b9da5867d2f7f5038b07))
- *(read-stream)* Verify saved snapshot status before signed catch-up (#619) ([b4b886e](https://github.com/scbrown/seeds/commit/b4b886eefb5599c513a1add8b5c06f8883593073))
- *(reader)* Verify warm ready selection after reopening a prerequisite (#620) ([e87bef7](https://github.com/scbrown/seeds/commit/e87bef72c861f8992cc04e5a12e4643ef9c15a4b))

## [0.51.2] - 2026-12-28

### Fixed

- *(apt)* Ignore incomplete package entries and reject unusable indexes (#607) ([522deef](https://github.com/scbrown/seeds/commit/522deef9cfdf034044ba0faf4957abf4759c717e))

## [0.51.1] - 2026-12-27

### Fixed

- *(intake)* Replace duplicate hints only after complete edit checks ([fa9a49f](https://github.com/scbrown/seeds/commit/fa9a49fdba981fca9a485464fdc93239ecd761a9))
- *(intake)* Discard duplicate checks for superseded revisions ([989fe3b](https://github.com/scbrown/seeds/commit/989fe3bc355fdd4a2dde4135f120ae0e0e84e15b))

## [0.51.0] - 2026-12-26

### Added

- *(reader)* Report saved snapshot progress and failed writes (#605) ([2bdd51d](https://github.com/scbrown/seeds/commit/2bdd51d9cbdddc12820d85d3f3218ca6ad4ba932))

## [0.50.3] - 2026-12-26

### Fixed

- *(remote)* Confirm replayed signed writes by their own marker (#603) ([8c0d118](https://github.com/scbrown/seeds/commit/8c0d118080bab598f28e20f75d943c122f4cf0da))
- *(cli)* Preserve bounded read refusal reasons in result JSON (#604) ([971bc99](https://github.com/scbrown/seeds/commit/971bc99358f9305c5d6b7ef838afb2a122eddc9b))

### Testing

- *(snapshot)* Synchronize busy board commits with image writes (#601) ([56e979b](https://github.com/scbrown/seeds/commit/56e979bfa3621c7e1ceb254071f949314a3ec024))

## [0.50.2] - 2026-12-26

### Perf

- *(ready)* Answer every ready selection from one board scan (#590) ([5ae7f22](https://github.com/scbrown/seeds/commit/5ae7f2232802be6dc95428327c2f6ed09087529f))
- *(ready)* Stop counting dependents that ready never prints (#600) ([6df7f67](https://github.com/scbrown/seeds/commit/6df7f67b5074fc11c3c7a7c04ea8769ce08027ec))

## [0.50.1] - 2026-12-25

### Fixed

- *(create)* Take the next id when another create took it first (#594) ([acc33a3](https://github.com/scbrown/seeds/commit/acc33a3e7e58ec84aa5d2e67620fb581582bd76f))

## [0.50.0] - 2026-12-25

### Fixed

- *(read-stream)* Say when a new copy is needed after a split goes back (#591) ([23f3a04](https://github.com/scbrown/seeds/commit/23f3a04a85085f599d3d6ab10678e9fa048f5f05))

## [0.49.2] - 2026-12-25

### Documentation

- *(read-stream)* Going back after a split needs a new copy (#588) ([ddd9bf8](https://github.com/scbrown/seeds/commit/ddd9bf80e9c5eb176ae80a330e8dcd5e0913f3a6))

### Fixed

- *(ready)* Read typed directive links in one pass over the directives (#585) ([30a712a](https://github.com/scbrown/seeds/commit/30a712a5b9064f3016f5c366bd11d8ea106a49ee))
- *(release)* Treat a partial pendant asset set as not there yet ([bdfed33](https://github.com/scbrown/seeds/commit/bdfed3305adbdfcd9303145ce301f472d7fcb587))
- *(create)* Say when the duplicate resolver was not queried (#589) ([1dc89e2](https://github.com/scbrown/seeds/commit/1dc89e2bf52182da39380151bda23afdf2124e39))

## [0.49.1] - 2026-12-24

### Fixed

- *(read-stream)* Refresh the restart image from the stream, not the live replica (#583) ([e09db4f](https://github.com/scbrown/seeds/commit/e09db4fbb816dd39520802a89a1a6f281bb0f5f8))

## [0.49.0] - 2026-12-24

### Added

- *(show)* Opt-in Spend line from a Quipu stored query (#581) ([be36aee](https://github.com/scbrown/seeds/commit/be36aee8e39f319344216f6a1e09b5a586200ef0))

## [0.48.0] - 2026-12-24

### Added

- *(waits)* Record the CI run an in-review seed waits on (#578) ([29182c0](https://github.com/scbrown/seeds/commit/29182c05188d757401aded5d12771de8cc049bf5))
- *(read-stream)* Follow a split board to its owner, or refuse (#579) ([0799787](https://github.com/scbrown/seeds/commit/079978726d5984e278bf34d4caeab599356b542e))

## [0.47.3] - 2026-12-24

### Fixed

- *(read-stream)* Keep the image write inside the reader's memory limit (#576) ([0696a56](https://github.com/scbrown/seeds/commit/0696a5650bc7e398a79e00e1a512d1ffd1658868))

## [0.47.2] - 2026-12-23

### Added

- *(read-stream)* Time a client's wait to be accepted by the reader (#574) ([57fcc3c](https://github.com/scbrown/seeds/commit/57fcc3c89925dae9dc501a464ee40ee37c40e142))

## [0.47.1] - 2026-12-23

### Fixed

- *(read-stream)* Read the live head without scanning the board (#572) ([8401f56](https://github.com/scbrown/seeds/commit/8401f56656489bcfd92e044b94440e307031dba1))

## [0.47.0] - 2026-12-23

### Added

- *(ready)* Show validated bound hauls at the first member’s rank (#564) ([22472bf](https://github.com/scbrown/seeds/commit/22472bfe2e7cef1b11d6fe8e02ccc00cd914a320))

### Fixed

- *(reader)* Retry interrupted snapshots sooner and report image age (#568) ([576abed](https://github.com/scbrown/seeds/commit/576abedf676239a285c5fa8cdbe8495e19d166ac))
- *(read-stream)* Report a failed temp cleanup with the published state (#571) ([a4c8af6](https://github.com/scbrown/seeds/commit/a4c8af65920ffb24afaf1a68f70ac9f64dbbfb38))

### Perf

- *(ready)* Select push replica candidates in one indexed read (#569) ([df155f8](https://github.com/scbrown/seeds/commit/df155f8a115301dcb0bac65684055b0be90b67a1))

## [0.46.1] - 2026-12-23

### Fixed

- *(blockers)* Require explicit graphs for split project lookups (#565) ([5b8e81b](https://github.com/scbrown/seeds/commit/5b8e81b21bd7313d857a30c119e50b23232502f1))
- *(reader)* Keep serving board reads during restart image writes (#567) ([d3cd23e](https://github.com/scbrown/seeds/commit/d3cd23ed40169e4c9375eaa8479add782f309b96))

## [0.46.0] - 2026-12-23

### Fixed

- *(remote)* Scope split board snapshots and message reads to their owners (#560) ([11f2a06](https://github.com/scbrown/seeds/commit/11f2a06a44c3f9d833197e0d8165f952083ec532))
- *(history)* Distinguish owner and epoch refusals on split reads (#562) ([242c716](https://github.com/scbrown/seeds/commit/242c716ea07c2062677273449b07ef854883f902))
- *(reader)* Keep replay moving when the challenge queue fills (#563) ([fab5d0c](https://github.com/scbrown/seeds/commit/fab5d0c2a3ac391d2a79c84fe48b653af2fe59df))

## [0.45.1] - 2026-12-23

### Fixed

- *(remote)* Report indeterminate status for busy reads after writes (#558) ([dfd6727](https://github.com/scbrown/seeds/commit/dfd6727d4611b7a116f20a32cb3fff83c7723d4d))

## [0.45.0] - 2026-12-23

### Added

- *(haul)* Model nonblocking membership and exclude hauls from board counts ([cc1fb4e](https://github.com/scbrown/seeds/commit/cc1fb4e7c2427eb5ad69fcf8cb5871880ecf2240))
- *(haul)* Create, inspect and edit ordered context plans atomically ([dc3165c](https://github.com/scbrown/seeds/commit/dc3165c05c74d504ebf2b62167ef20b697e3f558))
- *(metrics)* Send an optional agent class with Quipu requests (#552) ([d2481ec](https://github.com/scbrown/seeds/commit/d2481eccd39e84f6d29a2561f91c464b525d8222))
- *(haul)* Record job starts, finishes and actuals (#555) ([fe64e80](https://github.com/scbrown/seeds/commit/fe64e807dafb5a9a82c9ab6c26bf6a10f73f993d))

### Changed

- *(transfer)* Centralize forge selection and lint caller dispatch (#553) ([abb2266](https://github.com/scbrown/seeds/commit/abb2266c96f64ac3c7fc7bb04734c8f7774c1b94))

### Fixed

- *(haul)* Require a plan and ordered members when creating a haul ([1ae32e3](https://github.com/scbrown/seeds/commit/1ae32e3ff376b18bc1d435d5e92b2e131dac9d42))
- *(cli)* Keep successful quiet creates silent above the timing threshold ([438cb13](https://github.com/scbrown/seeds/commit/438cb13ee8f78faf2038ca62adeadba52df0ad81))
- *(cli)* Pin routed board reads to an owner transaction (#556) ([6f59ee3](https://github.com/scbrown/seeds/commit/6f59ee35efd699ce0359f62eca5935a656872423))

### Testing

- *(cli)* Drain complete show requests before returning fixture errors ([3e1c8dd](https://github.com/scbrown/seeds/commit/3e1c8ddcef6436f8154f09cc38fd259cd03f7623))
- *(cli)* Simplify the one-response HTTP fixture ([0ef6191](https://github.com/scbrown/seeds/commit/0ef6191f459e3fd51247db2c18c1c32a0db37c66))
- *(haul)* Verify store admission and quiet create refusals ([73c256e](https://github.com/scbrown/seeds/commit/73c256e1aa15f61a1f2a9aea6d859f269c6a713f))
- *(reader)* Isolate ready lookup cost after replica updates (#554) ([8cac4f1](https://github.com/scbrown/seeds/commit/8cac4f10b1605976c2ff078d5668114afa67a86d))

### Perf

- *(intake)* Run remote create duplicate checks concurrently (#557) ([c16143d](https://github.com/scbrown/seeds/commit/c16143dbe0d709c3214378c6e329f5bc55f690af))

## [0.44.10] - 2026-12-21

### Fixed

- *(release)* Warn and skip apt dispatch when the token is missing (#547) ([47b5b02](https://github.com/scbrown/seeds/commit/47b5b0212b3945a1039feaa02fa0ab8bfa084707))

## [0.44.9] - 2026-12-21

### Fixed

- *(remote)* Bound child ID lookups across identity graphs (#545) ([42645ef](https://github.com/scbrown/seeds/commit/42645ef9b8c449d6f66f5a1adaadcd19e5102a55))

## [0.44.8] - 2026-12-21

### Testing

- *(remote)* Count all signed pinned CLI requests for list and show (#542) ([4d0464f](https://github.com/scbrown/seeds/commit/4d0464f303e3053eae77b37e0ac87ebb94493182))

### Perf

- *(remote)* Bound current list pages and exact show reads (#544) ([e0f52df](https://github.com/scbrown/seeds/commit/e0f52df7f9c8f5370b2056b5a77beabc53a30f10))

## [0.44.7] - 2026-12-20

### Testing

- *(remote)* Generate disk fixtures for pinned list history (#540) ([553dc66](https://github.com/scbrown/seeds/commit/553dc663bcc60f58edf2f4347507380434ee6ae6))

## [0.44.6] - 2026-12-20

### Perf

- *(inbox)* Check unread recipients before loading message facts (#538) ([c26b79f](https://github.com/scbrown/seeds/commit/c26b79f6954598e3eb686568e61af25a79056d6c))

## [0.44.5] - 2026-12-20

### Fixed

- *(remote)* Avoid pairwise joins when listing pinned history (#537) ([c120297](https://github.com/scbrown/seeds/commit/c120297f9a95612b4aa3f7e2c0df3813ceddea58))

### Perf

- *(remote)* Validate incoming dependency sources after pinned page selection (#534) ([553edcb](https://github.com/scbrown/seeds/commit/553edcb9d7f83a88a6f0d7d68e7f6f3913e30c97))
- *(remote)* Exclude hidden actions before grouping pinned pages (#536) ([dd2a2e7](https://github.com/scbrown/seeds/commit/dd2a2e7cf99d4f1485ee333ae908a4499a5aa0ac))

## [0.44.4] - 2026-12-20

### Fixed

- *(remote)* Bound pinned page joins and resolve exact shows in one snapshot (#532) ([f322a87](https://github.com/scbrown/seeds/commit/f322a875d6ddcb16af549ecceb6dd9a4a2d410ad))

### Perf

- *(create)* Batch child ID checks across related graphs (#533) ([b65e592](https://github.com/scbrown/seeds/commit/b65e592e03ada2e45f39f9af6ca34ad842461962))

## [0.44.3] - 2026-12-19

### Documentation

- *(pinning)* List the reads --at pins and the ones that refuse it (#525) ([9c675af](https://github.com/scbrown/seeds/commit/9c675afe9cc8b27c006f3510946a12f1f37aa48c))
- *(storage-modes)* Match the mode table to how sd selects storage (#526) ([cb6a523](https://github.com/scbrown/seeds/commit/cb6a523b9a043b6acf085ecdd52616021a64ecc6))

### Fixed

- *(seeds)* Protect deploy-operation ownership and exclude reservations from ready (#527) ([2d05703](https://github.com/scbrown/seeds/commit/2d05703232e1f36513d48332d34a02c3265350b1))

### Perf

- *(remote)* Bound pinned list pages before fetching facts and counts (#529) ([7aed5ba](https://github.com/scbrown/seeds/commit/7aed5ba1af507fb2dbb306853d92a1dce7f5370a))

## [0.44.2] - 2026-12-19

### Testing

- *(remote)* Pin scoped reads from the transaction log on older servers ([ad959a5](https://github.com/scbrown/seeds/commit/ad959a558bf8663faf5082b107df6d5570b08e3e))

### Perf

- *(remote)* Pinned show and list read only what they print ([def8db7](https://github.com/scbrown/seeds/commit/def8db794022ae38838f7392434b67f8f528f9c2))

## [0.44.1] - 2026-12-19

### Perf

- *(msg)* Read an unread backlog in one subject page and few fact batches (#521) ([ae6dfcf](https://github.com/scbrown/seeds/commit/ae6dfcf4fc5f867b207b5ea5d59c9de5272042e1))

## [0.44.0] - 2026-12-19

### Added

- *(status)* Exclude review and acceptance stages from ready work (#515) ([a579da1](https://github.com/scbrown/seeds/commit/a579da152c6b5701a4584a52c0ca4683001cd09e))
- *(update)* Guard parent closure on exact closed children (#516) ([52e2a47](https://github.com/scbrown/seeds/commit/52e2a473dd45609d9108bc3468aaf88b2c38e67e))

### Fixed

- *(blockers)* Observe embedded queries once per logical call (#518) ([dcc0a88](https://github.com/scbrown/seeds/commit/dcc0a882b8c006d92dea356e4db60376cc3430c0))
- *(update)* Allow guarded parent closure from review and acceptance (#520) ([7fdb79b](https://github.com/scbrown/seeds/commit/7fdb79b5b2e6cd226e4ab9b317787e005980a85d))

### Testing

- *(stats)* Prove sd stats and info over the served project summary (#519) ([c455ba6](https://github.com/scbrown/seeds/commit/c455ba67aa1ab8d5331fd480e7eece0fae557818))

## [0.43.9] - 2026-12-18

### Testing

- *(search)* Cover reversed terms and bounded remote requests (#513) ([0be9c78](https://github.com/scbrown/seeds/commit/0be9c78ec5e98b3cf479b1dc4192c6f83bec10b3))

### Perf

- *(remote)* Show an isolated work item in one query (#512) ([cb3ed63](https://github.com/scbrown/seeds/commit/cb3ed633d2f99d64fa190a913175d8d20e915159))

## [0.43.8] - 2026-12-18

### Added

- *(remote)* Use the Quipu operation allowlist for wrapper declarations (#509) ([163b3f3](https://github.com/scbrown/seeds/commit/163b3f32d6be84ba416ed1807d0df6360c0afbd4))
- *(release)* Alert on missing seeds versions in the apt canary index ([f1df943](https://github.com/scbrown/seeds/commit/f1df9436542a0fa501a0a249620d43d32d93b476))

### Fixed

- *(release)* Notify the signed apt repository after publication ([fcefeac](https://github.com/scbrown/seeds/commit/fcefeacb46edee942efc3892d94fdebd9d539fcd))

## [0.43.7] - 2026-12-18

### Fixed

- *(remote)* Pin one watermark per snapshot read ([1bb0ad4](https://github.com/scbrown/seeds/commit/1bb0ad40b5ba67fa2bebc1c3156641cd6702f535))
- *(remote)* Sign the watermark read and restore its error text ([8119477](https://github.com/scbrown/seeds/commit/8119477956d51a3bf8010219ab4fb4e3b9c603c2))
- *(remote)* Refuse a denied watermark and test the 404 fallback ([29aedf2](https://github.com/scbrown/seeds/commit/29aedf27df56be4f9a5df39f5dfee21651a52b80))

### Testing

- *(remote)* Use is_multiple_of in the pinned snapshot test ([2350f79](https://github.com/scbrown/seeds/commit/2350f7970bb60f08719e9d336a8e7e392aa213ee))

## [0.43.6] - 2026-12-18

### Perf

- *(read-stream)* Retain cached facts across replica proof renewals (#505) ([1996670](https://github.com/scbrown/seeds/commit/1996670066e6a8b4b83c0d4c13ea8aa79e48b3ee))

## [0.43.5] - 2026-12-18

### Perf

- *(list)* Bind the label before checking status in seed selection (#503) ([45182e8](https://github.com/scbrown/seeds/commit/45182e8930d1f5ba4959607659fda4747953c2bd))

## [0.43.4] - 2026-12-16

### Perf

- *(intake)* Skip advisory reads for closed and ineligible creates (#501) ([1fe782e](https://github.com/scbrown/seeds/commit/1fe782e74f265af98f1a1857d386ef8cd5c9d2f6))

## [0.43.3] - 2026-12-16

### Fixed

- *(msg)* Keep the presence probe for unread reads over many windows (#499) ([a190549](https://github.com/scbrown/seeds/commit/a19054927d9f154eb4040a23667395b2d2e47ef2))

## [0.43.2] - 2026-12-13

### Added

- *(create)* Time each phase of a slow create on stderr (#495) ([bcf7b82](https://github.com/scbrown/seeds/commit/bcf7b822f7bee3d3a272e23ff61faaf6de1489a5))

### Fixed

- *(remote)* Refuse a truncated SELECT instead of reading it as complete (#493) ([fa9f597](https://github.com/scbrown/seeds/commit/fa9f59791d363f5594298a728af559b6cdd1642f))
- *(read-stream)* Stage an offline snapshot without the socket or active image directory (#497) ([25ee085](https://github.com/scbrown/seeds/commit/25ee085ac2eec9f58bcffe0c06ed6bbe72307e53))
- *(mini)* Explain missing provenance registration before unbound writes (#498) ([03a97e3](https://github.com/scbrown/seeds/commit/03a97e3bf5aa663143bf73d29c869058ad6cde31))

### Testing

- *(read-stream)* Pin lossless typed cells for item and context projection reads (#494) ([11a9e42](https://github.com/scbrown/seeds/commit/11a9e424f86a7de4dd89fa4e9c97ada591366135))

## [0.43.1] - 2026-12-13

### Added

- *(mini)* Write proposals into standalone (UNBOUND) minis (#458) ([fbba507](https://github.com/scbrown/seeds/commit/fbba507a0a50b8de73b5d4c82da4ba63929f832d))

### Testing

- *(mini)* A refused out-of-scope graph leaves the home store untouched (#492) ([5c13cd6](https://github.com/scbrown/seeds/commit/5c13cd6f9d87c59cccda9e06f1fc5fca47e0fa42))

## [0.43.0] - 2026-12-13

### Added

- *(read-stream)* Refuse a staged snapshot that lags the live head (#489) ([8eed340](https://github.com/scbrown/seeds/commit/8eed340c4f79c7ebd2b0340e86dfbd13f19c8729))

## [0.42.1] - 2026-12-13

### Fixed

- *(remote)* A shed read is the BUSY kind (exit 9), not a message prefix (#486) ([8cdba04](https://github.com/scbrown/seeds/commit/8cdba04bc05b7c2b5a0e420b04dba6d4414942dd))

### Miscellaneous

- *(intake)* Cleanup: ask the capped closed window for cap + 1 distinct ids (#488) ([25366b6](https://github.com/scbrown/seeds/commit/25366b652db42d8ee31651dd037dabc6674dcf46))

## [0.42.0] - 2026-12-13

### Added

- *(read-stream)* Opt into strict RDF terms for projection queries ([130aa80](https://github.com/scbrown/seeds/commit/130aa80af195219622d7c71928a23039e6f49605))
- *(read-stream)* Answer BUSY (exit 9) while the reader is starting (#482) ([cfc9fe7](https://github.com/scbrown/seeds/commit/cfc9fe7f63d8dd17e4d54832c66d5231cc985de0))
- *(show)* Read one operations-log record under the project binding (#483) ([782291a](https://github.com/scbrown/seeds/commit/782291a0cdcad0a5acfea39e0dd917c59e53bc64))

### Documentation

- *(storage)* Describe the busy class, its one jittered retry and no narrowing ([4324d4b](https://github.com/scbrown/seeds/commit/4324d4b56f51bc8a0e338eef9b7a23eeda816aaf))

### Fixed

- *(read-stream)* Name the pinned input whose parent directory is unavailable (#478) ([c591aed](https://github.com/scbrown/seeds/commit/c591aedd18c65eb0494c6a8cc3daae6e9e4392ae))
- *(remote)* Sign each background read attempt exactly once (#480) ([1a13ae9](https://github.com/scbrown/seeds/commit/1a13ae9381cdd5caaeedade754acc3b1902a5f29))
- *(read-stream)* Write and resume snapshot images page by page (#484) ([c88b71d](https://github.com/scbrown/seeds/commit/c88b71ddbb1bd91c1eb905a51ca1ad2fe34cc817))
- *(remote)* A shed read is busy, retried once with jitter, never narrowed ([941c3c9](https://github.com/scbrown/seeds/commit/941c3c90d28982dffb2f13835649bf181d14b8f5))

### Testing

- *(views)* Pin ops records out of blocked and stale (#481) ([09c79c3](https://github.com/scbrown/seeds/commit/09c79c3907d33dc5ac3f2815eb0bec4674b1c1c3))

### Perf

- *(reads)* Select both hidden kinds in one index pass per graph (#476) ([f4cdef1](https://github.com/scbrown/seeds/commit/f4cdef14a6a1400574d2acd2c740e4b8358cbb96))

## [0.41.0] - 2026-12-12

### Added

- *(read-stream)* Stage a restart image offline with --write-snapshot (#473) ([37a0fc3](https://github.com/scbrown/seeds/commit/37a0fc3c6c97fe615812c30dab478692a9c218b2))

### Documentation

- *(troubleshooting)* Point slow push reads at the phase timer (#474) ([c35e3f1](https://github.com/scbrown/seeds/commit/c35e3f105dfcf5f7a39f764a9cdb023a0ee1c7e2))

### Perf

- *(read-stream)* Resume a restarted reader from its replica snapshot (#470) ([024198a](https://github.com/scbrown/seeds/commit/024198a555da68a6dd447892f47f2b959d1dfcb8))
- *(remote)* Read certified project summaries for info and stats (#472) ([4ba5e87](https://github.com/scbrown/seeds/commit/4ba5e87fb603e100c850dcf93128d716ac566ba8))

## [0.40.1] - 2026-12-12

### Perf

- *(read-stream)* Memoize current-state reads between replica transactions (#468) ([ee56ba1](https://github.com/scbrown/seeds/commit/ee56ba145362cdbac1ffa70ac84c9a1a0885b30c))

## [0.40.0] - 2026-12-12

### Fixed

- *(ready)* Typed directive links are UNKNOWN on a board projection (#464) ([44fcf4a](https://github.com/scbrown/seeds/commit/44fcf4a97da232a3f8910e932dc5741329022f29))
- *(ready)* Split directive evidence reads; hand typed links to the reader (#467) ([a985696](https://github.com/scbrown/seeds/commit/a985696f98fbda74b062cb8c90dac00770120cb8))

### Fixed

- *(ready)* Directive evidence is two separately bounded reads, board and typed, and board rows are packed. Before, the single response passed its 512 KiB bound on a large board, so `sd ready` against a remote primary applied no directive ordering at all
- *(ready)* A push-read client reads typed operator Directive links with its own read principal, caches them for five minutes, and hands them to the reader, so projection pages are complete again. A failed or stale read leaves the page marked partial
- *(ready)* On a push-read projection, typed operator Directive links are UNKNOWN instead of silently empty. Label evidence still orders the page, typed-only work keeps ordinary order, and the page is marked partial (`"directive_ordering": "partial"` on each `--json` row, plus a warning)

## [0.39.0] - 2026-12-12

### Added

- *(comments)* Guide splitting and bound default show history (#407) ([d714041](https://github.com/scbrown/seeds/commit/d714041d57e7e6fe5f52493fe73ff6f34c1826b9))

### Added

- *(comments)* `sd comments add` warns on stderr once a seed has 20 or more comments or 20,000 or more comment characters, naming the split step; it never refuses. Thresholds are configurable under `[comments]`, and `--quiet-fence` silences it

### Changed

- *(show)* `sd show --json` now returns the last five comments by default, like text output, with a `comments_omitted {count, chars}` field; `--all-comments` restores the full history and the previous output

## [0.38.6] - 2026-12-11

### Added

- *(history)* Read owner-qualified history on routed projects (#459) ([7b48b5f](https://github.com/scbrown/seeds/commit/7b48b5f34469752747c8e8f300385027801d71fc))

### Fixed

- *(list)* Account the hidden-kind footer inside the list span (#461) ([9f00122](https://github.com/scbrown/seeds/commit/9f00122811cca7e820f5dccf73e4de56c21aafe5))
- *(history)* Test the routed admission gate and refuse pre-cutover seeds (#462) ([fa631ef](https://github.com/scbrown/seeds/commit/fa631efb924f17c399c76c0deb25ad19910b27b2))

### Added

- *(history)* Read owner-qualified history on routed projects when the server admits it; keep the explicit refusal otherwise

### Fixed

- *(list)* Count the hidden asks/ops footer inside the list diagnostic span, so its reads no longer mark every span `phase_accounting_valid=false`; time `ready_ids` and `claims_of` there too
- *(list)* The hidden asks/ops count reads only the statuses it can count, not every closed ask/ops item
- *(history)* On a routed project, a seed migrated at cutover (earliest owner version above revision 1) now refuses explicitly with `history_precutover_routed` and the legacy read command, instead of a generic continuity error

## [0.38.5] - 2026-12-11

### Added

- *(labels)* Check repo:<owner>/<name> labels and advise when a work seed has none (#456) ([3a30906](https://github.com/scbrown/seeds/commit/3a30906a06c2ff2f4aa2b1c0e9b7f742e1b9345c))

## [0.38.4] - 2026-12-11

### Testing

- *(list)* Cover recursive footer counts through visible parents (#454) ([1f1d629](https://github.com/scbrown/seeds/commit/1f1d629ffc72162d85746fc9332079ce08f5127e))

## [0.38.3] - 2026-12-11

### Testing

- *(show)* Verify isolated decision gate presentation (#452) ([9cdf039](https://github.com/scbrown/seeds/commit/9cdf039b35a66da4831cc0c32dbbe75d87c4c96f))

## [0.38.2] - 2026-12-11

### Perf

- *(search)* Validate text matches with correlated existence checks (#450) ([7fb45e0](https://github.com/scbrown/seeds/commit/7fb45e03b566dc58b3cefd9669c3af86ff4929fc))

## [0.38.1] - 2026-12-10

### Perf

- *(inbox)* Bind the recipient before expanding message facts (#448) ([7acd2d5](https://github.com/scbrown/seeds/commit/7acd2d553c554b0737d6d513e44514cd9db42145))

## [0.38.0] - 2026-12-10

### Testing

- *(create)* Complete backend observation adapter (#446) ([a05651c](https://github.com/scbrown/seeds/commit/a05651c80b230789c7e226e37b5b1f7ad8938919))

## [0.37.1] - 2026-12-09

### Build

- *(deps)* Pin quipu-ai 0.19.18 and its SHACL engine (#443) ([6832702](https://github.com/scbrown/seeds/commit/68327027c79401df960f39e80be272e4f28be207))

## [0.37.0] - 2026-12-08

### Added

- *(mini)* Opt-in live mode routes actionable writes home and merges before close (#439) ([01e9936](https://github.com/scbrown/seeds/commit/01e9936d0f5d846f2edd14264707eadcb5df629d))

### Documentation

- Rename qpack to pendant (#442) ([079542b](https://github.com/scbrown/seeds/commit/079542b33622a0fbf97f9c4244e88762ee9a8ace))

## [0.36.2] - 2026-12-08

### Testing

- *(mini)* Run both integrity cases against the pinned Quipu release (#427) ([2db6c07](https://github.com/scbrown/seeds/commit/2db6c07fdd96dec415b5eac814ab033d776ed733))

## [0.36.1] - 2026-12-07

### Fixed

- *(inbox)* Restrict payload queries to admitted message windows (#436) ([1b49997](https://github.com/scbrown/seeds/commit/1b49997bc106f67189e3f1c3d83f94f550c3e7fc))

### Perf

- *(inbox)* Share count and page matching; bind payload lookup (#438) ([3ac8154](https://github.com/scbrown/seeds/commit/3ac8154005bb386daa0f9fe725ac74cc724fb498))

## [0.36.0] - 2026-12-07

### Added

- *(msg)* Bounded counted inbox, two-call send, recipient-guarded ACK (#435) ([7c87d42](https://github.com/scbrown/seeds/commit/7c87d425cf2fb5ab80a05c2d560d6fe04c82325a))

### Perf

- *(search)* One bounded query, client deadline, no retry (#433) ([b847488](https://github.com/scbrown/seeds/commit/b847488c6fad6b8536fc003e84e87418fd16fbd3))

## [0.35.8] - 2026-12-06

### Perf

- *(remote)* Reuse full facts for small list cohorts (#431) ([8a2392c](https://github.com/scbrown/seeds/commit/8a2392cfd869e070dbdfce75c5ef1bc3f241592e))

## [0.35.7] - 2026-12-06

### Fixed

- *(list)* Count hidden kinds without snapshotting the whole board (#428) ([9d07f58](https://github.com/scbrown/seeds/commit/9d07f58b5928bd2b75ce89e1a22c37ae13e5a0b6))

### Perf

- *(reader)* Qualify IPC reads and preserve scoped board lists (#430) ([44b63bc](https://github.com/scbrown/seeds/commit/44b63bce840e91dce9a0cba54e0f71c0db3b84c4))

## [0.35.6] - 2026-12-05

### Perf

- *(reads)* Use attribute indexes for local status selections (#411) ([66fba22](https://github.com/scbrown/seeds/commit/66fba2241fbc6a91dd4d391896c533e379174314))

## [0.35.5] - 2026-12-05

### Added

- *(reader)* Attribute freshness bounds to client phases (#423) ([bfdc170](https://github.com/scbrown/seeds/commit/bfdc17068a175a762684a53237129e2bb6ddb045))

### Fixed

- *(remote)* Close legacy projection capability probes (#421) ([7a3cf2a](https://github.com/scbrown/seeds/commit/7a3cf2a3c2c7f93162e178879792dfc704f16802))

## [0.35.4] - 2026-12-05

### Fixed

- *(reads)* Warn and retry once above client freshness cap (#419) ([18545df](https://github.com/scbrown/seeds/commit/18545df33db77a8e069fec66d8b55a1bd2d3b59a))

## [0.35.3] - 2026-12-05

### Fixed

- *(knowledge)* Regenerate source witnesses during CI and release builds (#410) ([94961c0](https://github.com/scbrown/seeds/commit/94961c005a58c6d2ff920fb96238a46575671560))

### Perf

- Use certified remote issue and status counts (#417) ([b0dd43e](https://github.com/scbrown/seeds/commit/b0dd43e2779fbfab1832e4d5c608e26e7215b5e0))

## [0.35.2] - 2026-12-05

### Fixed

- *(ranking)* Resolve directive ancestry from bounded flat evidence (#414) ([19a7486](https://github.com/scbrown/seeds/commit/19a7486814b64bf9a1bf70669dfce5e2179bdb84))
- *(ranking)* Negotiate the remote directive response format (#416) ([f884af4](https://github.com/scbrown/seeds/commit/f884af4d817340e61a917715a4e159f64c4841c2))

## [0.35.1] - 2026-12-04

### Added

- *(reads)* Add opt-in JSON push-read phase timer (#412) ([a400787](https://github.com/scbrown/seeds/commit/a400787e49ca855668abd23d10d10d4d720d5d6a))

## [0.35.0] - 2026-12-03

### Added

- *(search)* Match all terms in any order; quoted phrases and --any (#408) ([17bba54](https://github.com/scbrown/seeds/commit/17bba54afec50ea205cfc3eb0ea562d6ddcd2157))

## [0.34.0] - 2026-12-03

### Added

- *(mini)* Validate descriptors and run a two-agent merge lifecycle against the pinned Quipu release (#405) ([92406fe](https://github.com/scbrown/seeds/commit/92406fe6281552d0b9ee48bda31f371dd6914081))
- *(cli)* Show how many asks/ops the default list and ready hide (#406) ([a22ba60](https://github.com/scbrown/seeds/commit/a22ba60dc5622839d6e6d610a419ac043f3223b4))

### Fixed

- *(history)* Name the legacy read command in the routed refusal (#403) ([3eda2c7](https://github.com/scbrown/seeds/commit/3eda2c7b3c30c182480c3580821a05c47547abc9))

## [0.33.0] - 2026-12-02

### Added

- *(mini)* Explicit per-agent mini proposal mode on quipu-ai 0.19.10 (#399) ([87dd480](https://github.com/scbrown/seeds/commit/87dd48040d30b4eba194fb0c3a5ec37c9d5a7eb6))

## [0.32.0] - 2026-12-02

### Added

- *(remote)* Opt-in named read bearer for routed graph reads (#397) ([ab17b41](https://github.com/scbrown/seeds/commit/ab17b41a28cff68c3cfde6ed8328a59b52dce89d))

### Fixed

- *(info)* Skip empty changelog sections (#400) ([ed7b1c3](https://github.com/scbrown/seeds/commit/ed7b1c3739cdedae0b348c1da9a298411ef15599))
- *(history)* Refuse history for selected routed projects (#401) ([dbb4618](https://github.com/scbrown/seeds/commit/dbb4618dd60441f50f6ff5d69799e6c21ece0418))

### Fixed

- Refuse history on explicitly routed projects with exit 2 and the structured `history_unsupported_routed` diagnostic, before reading any partial history.

- Support opt-in user-level read bearer files for routed Quipu queries and resolution, preserving write authentication and reporting routed full-text limitations.

## [0.31.18] - 2026-12-01

### Fixed

- *(read-stream)* Accept current signed bootstrap manifests (#395) ([5edf66f](https://github.com/scbrown/seeds/commit/5edf66ffc20dce4c65290087d2d450fa903330e3))

## [0.31.17] - 2026-12-01

### Fixed

- Bind owner before explicit status selection (#393) ([fd1ad9a](https://github.com/scbrown/seeds/commit/fd1ad9a713c05407119470ba4a51fab13c84482c))

## [0.31.16] - 2026-11-30

### Fixed

- Keep owner-label selections fast across status families (#391) ([a20a993](https://github.com/scbrown/seeds/commit/a20a99330c7c8770e9655d7eb1005fc1a2ebeb17))

## [0.31.15] - 2026-11-30

### Perf

- *(list)* Filter labels after active-owner selection (#389) ([4822b64](https://github.com/scbrown/seeds/commit/4822b64c73690758d0b87566eadb71b01c42c4c6))

## [0.31.14] - 2026-11-30

### Fixed

- Use fast owner selection for non-open local statuses (#385) ([1fa4fe2](https://github.com/scbrown/seeds/commit/1fa4fe2725ac42f46f4dfc8d13d52209ce11f082))
- Use fast owner selection for non-open local statuses (#385) (#388) ([eb96f4a](https://github.com/scbrown/seeds/commit/eb96f4a6ec864c5e7dc3e007bd18b1984bc1bd01))

### Reverted

- Withdraw owner selection after failed main CI (#387) ([41ce3a7](https://github.com/scbrown/seeds/commit/41ce3a71d2d7e2d82037a80f130206b8237c1ccb))

## [0.31.13] - 2026-11-30

### Fixed

- Skip needless default-status scans in local lists (#383) ([6405428](https://github.com/scbrown/seeds/commit/6405428db05ff483eb4028a2d7644cc773b27d11))

## [0.31.12] - 2026-11-30

### Added

- *(diagnostics)* Split list backend phases and freshness outcomes ([31d38ff](https://github.com/scbrown/seeds/commit/31d38ff2c6e6d436e8492f8d4c8f6a0cc2ca07af))

## [0.31.11] - 2026-11-30

### Fixed

- *(comments)* Scope historical reads to the pinned target family ([65315c6](https://github.com/scbrown/seeds/commit/65315c619af43c5d8e3c9e7cf3a02a9ed13f5152))

## [0.31.10] - 2026-11-29

### Fixed

- Normalize accepted Unix sockets to blocking mode before reading push-stream requests (#368).

## [0.31.9] - 2026-11-29

### Added

- *(diagnostics)* Split list backend and local render timing (#376) ([ef37227](https://github.com/scbrown/seeds/commit/ef3722794a62487d67d0f2c6b4921ed609f1f637))

## [0.31.8] - 2026-11-29

### Added

- Opt-in graph-set client with durable attempt recovery (#356) ([2df98fa](https://github.com/scbrown/seeds/commit/2df98fad07022bb90cc7232187904dc26a44d3f4))

### Fixed

- *(graph-sets)* Consume verified zero-change terminal attempts ([0169b34](https://github.com/scbrown/seeds/commit/0169b34e8f9dc77b3c95d04d0eb079f67b0b1705))

## [0.31.7] - 2026-11-28

### Added

- Opt in to background Quipu reads with bounded backoff (#372) ([196fb44](https://github.com/scbrown/seeds/commit/196fb44a0e7e0d4593aec0b30610e0953aa184ed))

### Fixed

- Refuse closing items with non-terminal deploy admissions (#369) ([6da6592](https://github.com/scbrown/seeds/commit/6da65920d81a4001a380a8572f38b0d399a62c68))

## [0.31.6] - 2026-11-28

### Added

- *(metrics)* Use finite command task fallback when absent (#360) ([ea82058](https://github.com/scbrown/seeds/commit/ea82058b616f099f568bc979bcb99fe18d8f0dc2))

## [0.31.5] - 2026-11-28

### Perf

- *(remote)* Cache process-local signing audiences (#365) ([df5e656](https://github.com/scbrown/seeds/commit/df5e6564c5cfa98eb82c75a432200e888bc39da9))

## [0.31.4] - 2026-11-28

### Fixed

- *(asks)* Allow personal decisions without an epic link ([fa6a10e](https://github.com/scbrown/seeds/commit/fa6a10e9b5da53b3eca55e07180dc594c6c9d1cf))

## [0.31.3] - 2026-11-28

### Fixed

- *(native)* Classify and journal reader refusals (#358) ([480d9a8](https://github.com/scbrown/seeds/commit/480d9a842697db93f9cb9a24b4c76cb64531eb69))

### Perf

- *(remote)* Avoid per-row graph counts in ready (#357) ([72ee6f5](https://github.com/scbrown/seeds/commit/72ee6f51b307c14c6e8cf95cae7138b196997642))

## [0.31.2] - 2026-11-28

### Documentation

- Point the stack table at the intigraph organization (#353) ([9087f46](https://github.com/scbrown/seeds/commit/9087f4678ede7c96d8c9096cecab5f5623b9a63c))

## [0.31.1] - 2026-11-27

### Perf

- *(intake)* Read open seeds without their bodies for the duplicate gate (#350) ([55378ca](https://github.com/scbrown/seeds/commit/55378cad37303ba99643eec8b2a6d007e0b7ce8c))
- *(remote)* Send the connect health check unsigned (#352) ([416c46c](https://github.com/scbrown/seeds/commit/416c46c243317af33d770070b05b02aa43bd9de9))

## [0.31.0] - 2026-11-27

### Fixed

- *(push-reads)* Wait up to 5 s for freshness, send closed-inclusive lists to the primary (#348) ([7e9e5b5](https://github.com/scbrown/seeds/commit/7e9e5b5ce2da70e974db6fa98a5f2a5d337c1be9))

## [0.30.2] - 2026-11-27

### Documentation

- *(push-reads)* Record that the reader's memory is flat across runs (#340) ([6141a75](https://github.com/scbrown/seeds/commit/6141a75a84d0633afdb2fbeb40e08ae27f8b657b))

## [0.30.1] - 2026-11-27

### Fixed

- *(intake)* Bound the recently-closed hint corpus; over the cap it is UNKNOWN, never slow ([9e8384c](https://github.com/scbrown/seeds/commit/9e8384c18b277d9d3c3747085201bff4c443741a))
- *(intake)* A capped closed corpus says the hint is partial, not that the gate was skipped ( review) ([b79b530](https://github.com/scbrown/seeds/commit/b79b530843973dfc3c86ef6faff90d95574160d9))

### Perf

- *(remote)* Bulk facts reads 100 subjects per round trip ([5d5d1f9](https://github.com/scbrown/seeds/commit/5d5d1f9cecaf5b15a9204d0d554ac2c6d6ec18d0))
- *(create)* Directive hint /hybrid_search runs alongside the duplicate gate ([7c8a549](https://github.com/scbrown/seeds/commit/7c8a549a552caf37ebfb39db6711dfe9d5faddf6))

### Style

- Rustfmt ([0107388](https://github.com/scbrown/seeds/commit/0107388281dccf3210bcdaf0ba85e9da964ebafd))

## [0.30.0] - 2026-11-27

### Added

- Import a Dolt-backed bd board and lead the README as a beads drop-in ([20516cd](https://github.com/scbrown/seeds/commit/20516cd4686758c972c59402f86a6438549d3af2))
- *(intake)* Duplicate hints on create and edit, sd dupes for grooming (#337) ([de4e7b5](https://github.com/scbrown/seeds/commit/de4e7b5e0f99b651ef123346201756837218e9e9))
- *(lanes)* Triage and icebox lanes, WIP caps as data from config and graph ([9f96c81](https://github.com/scbrown/seeds/commit/9f96c81aa549ef79bd67ac2109db8b86ececbfef))

### Fixed

- *(blocked)* Read only unclosed seeds and their targets on a scoped backend (#339) ([27f809e](https://github.com/scbrown/seeds/commit/27f809e2c402aa3fb390659bdb8afe7da373dec4))
- *(lanes)* Address review of the lanes and WIP caps change ([98518fc](https://github.com/scbrown/seeds/commit/98518fc35ac76eb49003392ca5c92e35ddb94531))
- *(lanes)* Exclude the icebox from count and stats, refuse bad icebox data as a failure ([9d3915d](https://github.com/scbrown/seeds/commit/9d3915df7359d1374c4165f246d37e109715d246))

### Testing

- *(lanes)* Icebox projection fallback and remote lane cap truncation ([314b810](https://github.com/scbrown/seeds/commit/314b8105afe7080799f8d38e03c9260b24fa7110))

### Wip

- *(lanes)* Projection count falls back to SPARQL while a seed is iceboxed ([1354e22](https://github.com/scbrown/seeds/commit/1354e22987510b5c4ddfcd4280420eaba6786946))

## [0.29.2] - 2026-11-26

### Fixed

- *(read-stream)* Challenge every 1.5 s so the freshness peak stays inside read headroom ([c3833ed](https://github.com/scbrown/seeds/commit/c3833ed38a8b01add49b11427eaeb37db19e8b12))

## [0.29.1] - 2026-11-26

### Fixed

- *(remote)* Retry HTTP 429 reads after Retry-After, then a bounded busy error ([a44aa6d](https://github.com/scbrown/seeds/commit/a44aa6de306c4b88145c1cf930cdb71ccc93742d))

## [0.29.0] - 2026-11-26

### Added

- *(lanes)* Raise the Now lane cap to 10 ([79e830e](https://github.com/scbrown/seeds/commit/79e830e8f79d505666d8bb271a8da2737822a25c))

### Documentation

- *(knowledge)* Refresh the sd CLI source witness after the lane help change ([d84456e](https://github.com/scbrown/seeds/commit/d84456e462511badda182cb1c8537fdcf3030c35))

### Fixed

- *(read-stream)* Read the projection at head without as_of when the cut is the head ([cc49c05](https://github.com/scbrown/seeds/commit/cc49c05b421a64d5e708e971cc474e31740676d6))

### Testing

- *(az3d.1)* Phase-0 local projection query latency bench (ignored) ([930f31f](https://github.com/scbrown/seeds/commit/930f31f276f088119ab2e8632635184bffdeb324))

## [0.28.3] - 2026-11-25

### Added

- *(intake)* Hint the nearest operator directives when a new seed names none ([58c57db](https://github.com/scbrown/seeds/commit/58c57db3bd9f3a73c5170f7058e4ae21f3615327))

### Testing

- *(msg)* Read back an unreported read mark instead of unwrapping ([a03f40d](https://github.com/scbrown/seeds/commit/a03f40d436532d2888805c12f17e7b42a113ce4e))

### Perf

- *(msg)* Push the unread predicate into the remote listing query ([2399a4b](https://github.com/scbrown/seeds/commit/2399a4b7fa109cf739ec4a9409debebeeedc5fe0))

## [0.28.2] - 2026-11-25

### Fixed

- *(archive)* Scope operations-log protection to the exact IDs ([9aea582](https://github.com/scbrown/seeds/commit/9aea582b84aed8078d72f81b148160dd86392482))

## [0.28.1] - 2026-11-24

### Perf

- *(remote)* Coalesce empty message-window probes ([9fa7374](https://github.com/scbrown/seeds/commit/9fa737422f6df1285e52c1f3133489e7ceb6a15b))

## [0.28.0] - 2026-11-24

### Added

- *(archive)* Move machine records to an operations log ([c51fe9a](https://github.com/scbrown/seeds/commit/c51fe9ad273fa9619dfcd878646e6f8488404295))

### Fixed

- *(remote)* Reserve IDs across work and operations-log graphs ([2778639](https://github.com/scbrown/seeds/commit/2778639b5c5d677028529d40e248959a99d61128))

## [0.27.0] - 2026-11-24

### Fixed

- Refresh intake source witnesses and preserve dry-run relations ([57ff4fc](https://github.com/scbrown/seeds/commit/57ff4fc82b0306b1677ff2bdc8ceb6f8a0e34f93))

## [0.26.1] - 2026-11-24

### Added

- *(remote)* Enforce default-off shared HTTP request budget (#305) ([96cab32](https://github.com/scbrown/seeds/commit/96cab324bc9ed2fd81aa955fcac57764e3156bfd))

### Fixed

- *(read-stream)* Share opt-in Quipu request admission (#307) ([1b721b2](https://github.com/scbrown/seeds/commit/1b721b219a0671ee5a79fc89d31f1290d5e65214))

## [0.26.0] - 2026-11-23

### Added

- Separate overseer Asks from executable board work (#302) ([70f502d](https://github.com/scbrown/seeds/commit/70f502d22e8e1ba0cfccda43bcf15550a2692773))
- Settle overseer Asks atomically through Seeds (#303) ([0614201](https://github.com/scbrown/seeds/commit/0614201bcd181985faee17ebcf316755b2ac0cad))
- Add a disabled native Ask settlement port (#304) ([213c7f9](https://github.com/scbrown/seeds/commit/213c7f9966f443f4dbb3a844221ae10bead84018))

### Fixed

- *(read-stream)* Relay the reader's refusal reason to the consumer (#300) ([f58d7bf](https://github.com/scbrown/seeds/commit/f58d7bfdd918ec264bc13d2e648e08d92be47bcc))
- *(read-stream)* Challenge on demand when a read lacks freshness headroom (#301) ([e47bf57](https://github.com/scbrown/seeds/commit/e47bf578c9efa4adde5d226c81d68cead2702f1d))

### Perf

- *(spec)* Select bounded spec subjects before joining identifiers (#298) ([baeb29b](https://github.com/scbrown/seeds/commit/baeb29bc48a55fe7dcc82627ad5df7b0cafc4578))

## [0.25.0] - 2026-11-22

### Added

- Separate operations records from actionable work (#296) ([6495026](https://github.com/scbrown/seeds/commit/6495026d1fec30b067846a4143887e19a4c8b74d))

## [0.24.0] - 2026-11-20

### Added

- *(msg)* Messages expire after a configurable TTL, default 7 days (#293) ([b8feabf](https://github.com/scbrown/seeds/commit/b8feabf051b36545400c0b2d27cc2d8ebed76d2b))

### Fixed

- *(provenance)* Send the declared agent on signed reads, diagnostic only (#295) ([7bee62f](https://github.com/scbrown/seeds/commit/7bee62f30610137443791b0574d60308ec704f58))

## [0.23.3] - 2026-11-19

### Fixed

- *(read-stream)* 4s challenges and jittered capped reconnect (#292) ([85e8570](https://github.com/scbrown/seeds/commit/85e85702f703556711450037b5c138db6f886fdf))

### Perf

- *(read-stream)* Scoped local reads so a push-fed replica answers inside its freshness bound (#290) ([71b1020](https://github.com/scbrown/seeds/commit/71b10207a20689d1f1a3b20dd1f4424694cab5c4))

## [0.23.2] - 2026-11-18

### Perf

- *(changelog)* Read only closed seeds in the window, without comments (#288) ([c51b2ac](https://github.com/scbrown/seeds/commit/c51b2ac6ab30934c39459452ff9fbeebbe84a7ae))

## [0.23.1] - 2026-11-18

### Fixed

- *(read-stream)* Accept quipu's SSE id field and name bootstrap refusals (#286) ([67e66d2](https://github.com/scbrown/seeds/commit/67e66d2972d0d8e89896c9c3d833fb2a742a6e71))

## [0.23.0] - 2026-11-18

### Added

- Adopt Quipu project graphs with verified local migration (#279) ([c8ce4b2](https://github.com/scbrown/seeds/commit/c8ce4b2fea92e8335998c1902fa4380098cdaa8c))
- *(cli)* Admit configured signing paths before provider selection (#274) ([23d2c3e](https://github.com/scbrown/seeds/commit/23d2c3e41b5baaae0abb331347b3e7e30cbf79fd))

## [0.22.4] - 2026-11-16

### Fixed

- *(archive)* Move with constant subjects so quipu can slice the update (#283) ([ba599cf](https://github.com/scbrown/seeds/commit/ba599cf741fbcda5d1b65638e415e54286fed66a))

## [0.22.3] - 2026-11-14

### Fixed

- *(ci)* Deduplicate PR runs and supersede older checks (#278) ([853184c](https://github.com/scbrown/seeds/commit/853184c092fb0c9cce7acbca2a9dbb73450dd64f))
- *(messages)* Explicitly flag incomplete listings (#273) ([5abd078](https://github.com/scbrown/seeds/commit/5abd0787a08ec66093cfc6eebd3183c9b1e945cc))
- *(messages)* Restore explicit incomplete-listing status (#282) ([d521aca](https://github.com/scbrown/seeds/commit/d521acafa95788b9d4a2ec9eb8d7b151e9447bbd))

### Reverted

- Restore message listing behavior pending CI diagnosis (#281) ([5dcccb8](https://github.com/scbrown/seeds/commit/5dcccb8f05c73bd792983ee540db7d14d0daa9a0))

## [0.22.2] - 2026-11-14

### Fixed

- *(messages)* Avoid partial records at remote result caps (#270) ([c95eb1d](https://github.com/scbrown/seeds/commit/c95eb1ded3d22d0b8ed8cd22a730ecb08cfd6d33))
- *(release)* Retain intentional book demo recordings (#272) ([4aeb38a](https://github.com/scbrown/seeds/commit/4aeb38af6187728cea338db277917cee875a1441))
- *(messages)* Isolate exact target lookup from partition neighbours (#276) ([e04fad1](https://github.com/scbrown/seeds/commit/e04fad1117f9c7bfbbaf9631ccf6936230d9dd40))
- *(release)* Admit retained exact-message demo recordings (#277) ([6dc0a43](https://github.com/scbrown/seeds/commit/6dc0a4372eb7f99e0df61ea4e194c10a675632bb))

## [0.22.1] - 2026-11-12

### Perf

- *(search)* Bound metadata projection for broad matches (#268) ([243a449](https://github.com/scbrown/seeds/commit/243a449e4b3285196d6878abbfab6ec95e3c815f))

## [0.22.0] - 2026-11-12

### Added

- *(archive)* Sd archive / sd unarchive, archived counts in stats, archived writes refused (#266) ([ff1fa8e](https://github.com/scbrown/seeds/commit/ff1fa8e60260dedae857bbd31a0e472bca01aff4))

## [0.21.0] - 2026-11-12

### Added

- *(lane)* Work lane field with caps checked on write (#264) ([2157c5e](https://github.com/scbrown/seeds/commit/2157c5ecfc90853f1139b1aeafdb2a067d80d5bc))
- *(archive)* Read archived seeds by id; edges keep their status; ids stay owned (#265) ([06158ed](https://github.com/scbrown/seeds/commit/06158ed678c5dc6232af2196cd3bc60b00e6701d))

### Fixed

- *(reads)* Declare source and operation on signed reads (#262) ([4f8c37b](https://github.com/scbrown/seeds/commit/4f8c37b1aeb3692e11b84a79343aff34a0847b06))

## [0.20.1] - 2026-11-10

### CI/CD

- Notify homebrew tap on published release (#260) ([6527293](https://github.com/scbrown/seeds/commit/6527293793ea65a70a079b22356b3e1f5c1a7b9b))

### Fixed

- *(update)* Commit CAS-bound comments for matching assignments (#256) ([11c6a95](https://github.com/scbrown/seeds/commit/11c6a95390a91934de72c4d9541dc7613dd21b45))

## [0.20.0] - 2026-11-09

### Added

- Count observed deferral writes atomically (#254) ([4cf5b2f](https://github.com/scbrown/seeds/commit/4cf5b2f5ddb6d8e8473dd9f19c5ad2ec48a11764))

### CI/CD

- Cache pinned Quipu archives before remote tests (#258) ([03257c8](https://github.com/scbrown/seeds/commit/03257c826b348907100075a82881f68e84865bbb))

### Fixed

- *(errors)* Preserve typed tracker errors and ambiguous mutation outcomes (#257) ([9f95686](https://github.com/scbrown/seeds/commit/9f95686b0df41b140b0b7f665cdcc06220e481ee))

### Perf

- *(remote)* Skip registry discovery for existing comments (#259) ([9f51d42](https://github.com/scbrown/seeds/commit/9f51d423b2e199ec302a497352114fabd053bad8))

## [0.19.2] - 2026-11-06

### Fixed

- Qualify projection counts against locked release features (#252) ([d578951](https://github.com/scbrown/seeds/commit/d57895187ff570d41845624d7280ad259c56f1e7))

## [0.19.1] - 2026-11-06

### Perf

- *(update)* Avoid comment history hydration for field-only updates (#250) ([17c97a6](https://github.com/scbrown/seeds/commit/17c97a6cd90ca72fade798d447c4b04647c48652))

## [0.19.0] - 2026-11-06

### Fixed

- *(messages)* Include every live window in explicit message reads (#247) ([61424c3](https://github.com/scbrown/seeds/commit/61424c369a15a9017af7cbce5e024c3cd0e27e8e))

## [0.18.0] - 2026-11-06

### Added

- *(history)* Expose qualified retained facts explicitly (#246) ([ca81d52](https://github.com/scbrown/seeds/commit/ca81d52fd73d9e9219c071445fed7338a4368310))

## [0.17.0] - 2026-11-06

### Fixed

- *(update)* Expose revision conflicts and verify uncertain operation identity (#230) ([2b9a2ef](https://github.com/scbrown/seeds/commit/2b9a2ef2a6c14430c65d2322a86510f10c9ecb77))

## [0.16.0] - 2026-11-05

### Added

- *(blockers)* Target reconciliation and pending events to one seed (#231) ([90ebfa1](https://github.com/scbrown/seeds/commit/90ebfa122684504642fbe6c22755692d65392f30))
- *(sdk)* Consume qualified retained MAIN fact history (#244) ([5225e10](https://github.com/scbrown/seeds/commit/5225e108bd6d30132d0f2367b1bd2647eda099f4))

### Fixed

- *(release)* Keep targeted-unlock demo logs tracked past .gitignore (#242) ([7f98be4](https://github.com/scbrown/seeds/commit/7f98be434ba383ba67cc35b0c8f131934e1f22cd))

## [0.15.0] - 2026-11-05

### Added

- Add one-shot GitHub issue transfers (#233) ([3432f22](https://github.com/scbrown/seeds/commit/3432f224821e764b271b49afd33e34b989efab9a))

## [0.14.0] - 2026-11-05

### Added

- *(tls)* Configure pinned CA roots for Quipu HTTPS (#240) ([79e3f8d](https://github.com/scbrown/seeds/commit/79e3f8dbd732b4d6fad2e08c8dd16111768c382f))

### Documentation

- Use Tambo in current installer guidance and CLI pointers (#237) ([b50b9c5](https://github.com/scbrown/seeds/commit/b50b9c5e7e034d3281b9da90474c906a2e469b77))

## [0.13.0] - 2026-11-05

### Fixed

- Require pinned embedding providers in repository shares (#235) ([33b6eca](https://github.com/scbrown/seeds/commit/33b6eca8755ccb3a63edaa72cc9793534a6c77f7))
- *(show)* Bound human comment display while preserving complete default JSON (#229) ([71300ad](https://github.com/scbrown/seeds/commit/71300ad4b44343ddc179f31eb11e958a647f979c))
- *(demos)* Track the comment-fold demo recordings (#236) ([ca1735f](https://github.com/scbrown/seeds/commit/ca1735f022a5dae66eaac6bcaeb1c8f8442d5d66))

### Perf

- *(list)* Correlate owner type checks after indexed selection (#232) ([9c43c74](https://github.com/scbrown/seeds/commit/9c43c748c04f415c53b0688b279b4f9d5514ff66))

## [0.12.0] - 2026-11-04

### Added

- *(msg)* Crew mail as schema:Message in per-week window graphs (sd msg) (#220) ([ceb7424](https://github.com/scbrown/seeds/commit/ceb74249771fa47280a7ac1ea42719255e7e9cbe))

## [0.11.2] - 2026-11-04

### Added

- *(share)* Publish pendant entities under w3id.org/intigraph names (#225) ([d12bd1c](https://github.com/scbrown/seeds/commit/d12bd1cf3eeca1d121f93eba23b7bf3843b8d5ea))

### Fixed

- Scope reparent validation to ancestor reads (#227) ([6c2eafe](https://github.com/scbrown/seeds/commit/6c2eafe80288c2aa9298d28a490a0b9126e862a6))

## [0.11.1] - 2026-11-04

### Fixed

- *(read-stream)* Stream the operator bootstrap instead of a 256 MiB read (#223) ([6652891](https://github.com/scbrown/seeds/commit/66528914f0cbcd837353934c88cda41396dd8e0b))

## [0.11.0] - 2026-11-02

### Perf

- *(list)* Sd list --all on the live board in ~32s instead of ~620s (#219) ([53ca1d1](https://github.com/scbrown/seeds/commit/53ca1d117cb9e5a200ecf26605b6e668a88c693d))

## [0.10.3] - 2026-11-02

### Perf

- *(count)* Drive scoped counts from the assignee/priority cohort (#218) ([9721304](https://github.com/scbrown/seeds/commit/97213044bc80bb98dbd4c1b468304ba35306be42))

## [0.10.2] - 2026-11-02

### CI/CD

- *(release)* Build macOS arm64 archives on macos-15 (#213) ([f827d80](https://github.com/scbrown/seeds/commit/f827d806b8e3edd630242f9ae039c0501fb10aff))

### Fixed

- *(share)* Admit tracked agent-file aliases in the release snapshot (#215) ([2be764c](https://github.com/scbrown/seeds/commit/2be764ca16f07fa8ffe9b0c628973f174f78f2a1))
- *(reads)* Pin quipu to main and require signed transaction bodies (#216) ([a609176](https://github.com/scbrown/seeds/commit/a6091768dfd9633b0ba01d7ad445773d5e7124d3))
- *(release)* Depend on the published quipu-ai 0.16.6, not a git pin (#217) ([0bbc868](https://github.com/scbrown/seeds/commit/0bbc868a6ed025765003557f6979e29e2009d1fc))

## [0.10.1] - 2026-10-30

### Fixed

- *(comments)* Confirm the intended writer after a lost response (#211) ([ffa40aa](https://github.com/scbrown/seeds/commit/ffa40aa3cc2af40b98d58622e8c0bb133597c5f2))

## [0.10.0] - 2026-10-30

### Added

- *(cli)* Sd prime per the stack prime contract (#204) ([a50d2ac](https://github.com/scbrown/seeds/commit/a50d2ac4e218b983612a92fd64b124ee4b98f8bd))
- *(reads)* Consume push projections through private IPC (#210) ([81d16bc](https://github.com/scbrown/seeds/commit/81d16bc4d3d7a21e4769976dbe02d05fb34aa89f))

### Documentation

- *(readme)* Record native work capture in an isolated fixture (#208) ([1c8b4d8](https://github.com/scbrown/seeds/commit/1c8b4d877963aee44d9e103a2309bd5f0c140904))
- *(readme)* Follow the shared stack sections (#209) ([46c05b1](https://github.com/scbrown/seeds/commit/46c05b1e2f1452069abd2bdce667d92846de960c))

### Fixed

- *(shapes)* Exempt explicit quechua:ScheduledJob from board constraints; keep the Action target (#206) ([d1c31e8](https://github.com/scbrown/seeds/commit/d1c31e8a43a93c4b14085dc5d6e461fdb414ff26))

## [0.9.0] - 2026-10-26

### Added

- *(attest)* [**breaking**] Sign quipu-write-v2, bound to the receiving store (needs quipu-ai >= 0.12.0) (#198) ([b1f2acd](https://github.com/scbrown/seeds/commit/b1f2acd1129a9feff27b7c1b3d1e19a3bbc1da64))

## [0.8.3] - 2026-10-25

### Added

- *(projection)* Consume the shared applier for board reads (#193) ([adfd266](https://github.com/scbrown/seeds/commit/adfd266837a1cd01682077472e4980eed7a20c88))

## [0.8.2] - 2026-10-25

### Added

- *(remote)* Say when a read comes from a Quipu read replica, and how stale it is (#199) ([1fe6560](https://github.com/scbrown/seeds/commit/1fe65608e22005021533613fa1c19cdbbce8df0e))

## [0.8.1] - 2026-10-25

### Fixed

- *(provenance)* Label Quipu requests by CLI command (#196) ([02b6127](https://github.com/scbrown/seeds/commit/02b61272739d16343929b13831f49230ae8fa3ec))

## [0.8.0] - 2026-10-24

### Fixed

- *(auth)* Observe shared-key actor mismatches by default (#194) ([76b2563](https://github.com/scbrown/seeds/commit/76b2563dd5e42a511501a1a9c268f549be68b040))

## [0.7.2] - 2026-10-24

### Added

- *(shapes)* Govern optional deferral provenance (#185) ([8e35ce9](https://github.com/scbrown/seeds/commit/8e35ce9b768aa71896aaf8965705c97a8cab234f))

### Fixed

- *(work)* Keep ASK-class decisions visible (#184) ([e324b0c](https://github.com/scbrown/seeds/commit/e324b0c8d363ac95808fac22f3bb52f3dc55c4eb))

## [0.7.1] - 2026-10-23

### Documentation

- Synchronize the canonical stack overview (#191) ([d96f6a0](https://github.com/scbrown/seeds/commit/d96f6a063e768fae505693f1a464bb5608cee312))

### Fixed

- *(search)* Include descriptions in default search (#161) ([02feead](https://github.com/scbrown/seeds/commit/02feead38d71ccb3ca1128195c547eb590482226))

## [0.7.0] - 2026-10-23

### Added

- Derive signed write actors from authenticated identity (reland #167) (#190) ([fbacbde](https://github.com/scbrown/seeds/commit/fbacbde827e9cad269a6a986943683c5ab4151d2))

## [0.6.7] - 2026-10-22

### Perf

- *(remote)* Read a seed and its comments in one query (#182) ([82d746a](https://github.com/scbrown/seeds/commit/82d746aecbdbd54793f38000e0aee3ebb74e3b7e))

## [0.6.6] - 2026-10-22

### Added

- Add verified installer and concise stack guide (#170) ([41b1810](https://github.com/scbrown/seeds/commit/41b1810500e9561e4c1dff7e4a704926ed651bab))

## [0.6.5] - 2026-10-21

### Documentation

- Clarify Bobbin and Yupana stack descriptions (#179) ([aead072](https://github.com/scbrown/seeds/commit/aead0722da829f91ef5f99c0bf2ad2ef410d2d23))

## [0.6.4] - 2026-10-21

### Miscellaneous

- Relicense under Apache-2.0 (#178) ([bd03a34](https://github.com/scbrown/seeds/commit/bd03a343ad63e25e8492ffdd994c45f27bda9b07))

## [0.6.3] - 2026-10-21

### CI/CD

- *(release)* Verify the repository pendant only for an admitted publisher (#174) ([5090d08](https://github.com/scbrown/seeds/commit/5090d08b6f8f01a2f53c57d91b340cad5b04326d))

### Perf

- *(query)* Reduce repeated owner status discovery joins (#173) ([ad427d2](https://github.com/scbrown/seeds/commit/ad427d213f13a9c7f1ab167677b44a43922eab6c))

## [0.6.2] - 2026-10-21

### Added

- *(pendant)* Repository-owned Seeds pendant with sealed alignment carrier (#171) ([f362d85](https://github.com/scbrown/seeds/commit/f362d85f10b13994df6ba89a8d18881dbe072316))

### Fixed

- *(release)* Compare API rustdoc with committed dependency locks (#168) ([b6d27c3](https://github.com/scbrown/seeds/commit/b6d27c3e945ea55d004a296f65f6479b343e3738))
- *(ready)* A lapsed deferral is ready again without reopening it (#172) ([db703a5](https://github.com/scbrown/seeds/commit/db703a579c74c2f1c82ba30f297242a542a76528))

## [0.6.1] - 2026-10-19

### Documentation

- Verify the apt signing key before trusting it (#157) ([a7bcf94](https://github.com/scbrown/seeds/commit/a7bcf94a290dc70b1e8c8002827fc6591c1fea7d))

## [0.6.0] - 2026-10-17

### Added

- *(rank)* Order work within priority without changing deadlines (#158) ([e760c8b](https://github.com/scbrown/seeds/commit/e760c8b3fd8f871c0681a97b91b23a3f546233e3))
- Accept command-scoped credential descriptors (#163) ([5e62930](https://github.com/scbrown/seeds/commit/5e6293036c83ca43c0c57968744cdec7133cad4e))
- Admit credential providers before native execution (#164) ([fcc6388](https://github.com/scbrown/seeds/commit/fcc63882193495631b8c094a02eaf7018353cb5c))

### Documentation

- Describe current storage and provenance behavior (#162) ([fcc06c4](https://github.com/scbrown/seeds/commit/fcc06c4d1c59b59e3d8254185f20753114c5de25))

### Fixed

- *(docs)* Keep demo artifacts outside ignored log paths (#159) ([f997e13](https://github.com/scbrown/seeds/commit/f997e13e88dafe8bde9b6e6a4dcf23aebab771e6))

## [0.5.0] - 2026-10-17

### Added

- Replace specifications with versioned owner acknowledgements (#141) ([525ab6a](https://github.com/scbrown/seeds/commit/525ab6ad6edffc9eba8af1d12539d2179f728a33))
- *(provenance)* Attribute remote reads to parsed CLI command (#156) ([5340550](https://github.com/scbrown/seeds/commit/5340550041fcde4338ca375d588bf5a4b1e1e95d))

### Documentation

- Install from the signed apt repository (#155) ([c2871d9](https://github.com/scbrown/seeds/commit/c2871d986f997b03b80bd62af3c77a3099bd9d00))

### Fixed

- Bound remote reads and batch epic creation (#153) ([e7f52ef](https://github.com/scbrown/seeds/commit/e7f52ef591a8c4a8878cee221fcfde59a045ad35))
- *(cli)* Use seed terminology in instructions and help (#154) ([2635e72](https://github.com/scbrown/seeds/commit/2635e72b6b69a6684a673a0beee5d11d9fa8c294))

## [0.4.2] - 2026-10-16

### Added

- Add an unwired verified acquisition library API (#150) ([096260f](https://github.com/scbrown/seeds/commit/096260ffecab501184564728b550df92d50faff4))

### Fixed

- Allow checked-in acquisition demo recordings (#151) ([0739b82](https://github.com/scbrown/seeds/commit/0739b8222522d785720397c1030feea1986db195))

### Perf

- Push full-field search through the substring readiness contract (#148) ([01dc869](https://github.com/scbrown/seeds/commit/01dc869b0ad4c21e7483ec0966d43e3082e91fb2))

## [0.4.1] - 2026-10-15

### Documentation

- Include shantytown in the shared Quipu stack (#146) ([4a0715d](https://github.com/scbrown/seeds/commit/4a0715d35320b8ab163f7eec79ca3ef14b8cff72))

### Fixed

- *(remote)* Match integer counts and history to current server contracts (#145) ([7adf742](https://github.com/scbrown/seeds/commit/7adf74220219daa3005c9bba6e04c4b827845dcb))

## [0.4.0] - 2026-10-15

### Added

- *(blockers)* Reconcile external prerequisites and retain unlock receipts (#139) ([b244b83](https://github.com/scbrown/seeds/commit/b244b83f9c82b20f4026cfe8e6f16df6409982f7))

### Documentation

- *(key)* Link the end-to-end agent identity guide (#135) ([ff46437](https://github.com/scbrown/seeds/commit/ff464372c8d92cfdcfb954e234bdd1f7c52a845e))
- Synchronize the stack overview (#137) ([3003e77](https://github.com/scbrown/seeds/commit/3003e779bf9c86beaf561868551dc620d75ac551))
- Describe the stack around Quipu shared knowledge (#140) ([aeee504](https://github.com/scbrown/seeds/commit/aeee5044e35665f99914ac5245900e471d67a6e9))

### Fixed

- Retire stale deferral metadata on reactivation (#142) ([b90e2e8](https://github.com/scbrown/seeds/commit/b90e2e8af0595921e3068738b629c81a1542186b))

### Testing

- Prove bounded qualified acquisition controls (#144) ([fb945e9](https://github.com/scbrown/seeds/commit/fb945e9da3b7899d163705e9ca3fe78f0ccf74ae))

### Perf

- Combine remote vocabulary and presence preflight (#143) ([14e150a](https://github.com/scbrown/seeds/commit/14e150a0116b0d4a0e171b7f6192a83efb74b578))

## [0.3.0] - 2026-10-14

### Fixed

- *(deps)* Read dep list and dep remove from the item, not the whole board (#132) ([0b6ee84](https://github.com/scbrown/seeds/commit/0b6ee8447496a46c75d98ef72e53114794924186))

### Perf

- *(remote)* Remember that the ephemeral graph holds facts (#133) ([2c7b05a](https://github.com/scbrown/seeds/commit/2c7b05aa2c71d6f61995417b58bb5a5f34c74bbc))

## [0.2.6] - 2026-10-13

### Fixed

- *(reads)* Distinguish missing caller from SDK producer (#130) ([1e56ca5](https://github.com/scbrown/seeds/commit/1e56ca5b7b1bbc90874043e693fc67d7b481132d))

## [0.2.5] - 2026-10-12

### Documentation

- Align Seeds install examples with published 0.2.4 ([f487858](https://github.com/scbrown/seeds/commit/f487858fe7b90d14883f81ed3cb536fc0e381ed5))

### Fixed

- *(history)* Scope reads to one item and refuse detected version gaps (#129) ([fed90bc](https://github.com/scbrown/seeds/commit/fed90bc8a8183ec6e046c47b51400388e86773f9))

## [0.2.4] - 2026-10-11

### Fixed

- Scope status transition reads to requested items (#125) ([f737d25](https://github.com/scbrown/seeds/commit/f737d25a206ac6af351f005191cb88716e643303))

## [0.2.3] - 2026-10-11

### Fixed

- Scope current comment reads to the named item (#123) ([6b2bfc2](https://github.com/scbrown/seeds/commit/6b2bfc2ee0a62b0e0f721103a23a5e8b30bfc5cd))

## [0.2.2] - 2026-10-10

### Fixed

- *(remote)* Bound owner readiness discovery and attach explicit task metadata (#121) ([92274d3](https://github.com/scbrown/seeds/commit/92274d3abc18f646d618211eb512ae638f5b942d))

## [0.2.1] - 2026-10-10

### Fixed

- Refuse ignored routing overrides during init (#119) ([3259dc8](https://github.com/scbrown/seeds/commit/3259dc8a7b5c53076ed7e58149035d590b9073f0))
- Refuse unsupported remote export pins and disclose artifact origin (#120) ([df451a7](https://github.com/scbrown/seeds/commit/df451a76c6414b9382c6cfa7cd962f60a2591e23))

### Miscellaneous

- Remove generated Python bytecode (#116) ([74a0caf](https://github.com/scbrown/seeds/commit/74a0caf57971088bba793d60ce525d5deec9d593))
- Migrate dogfood pendant to current vocabulary (#118) ([c14c032](https://github.com/scbrown/seeds/commit/c14c0322ead85e9e70269ecdbb0415a34c18dea9))

## [0.2.0] - 2026-10-09

### Added

- *(shapes)* Add remote Seeds admission profile (#108) ([497b9a9](https://github.com/scbrown/seeds/commit/497b9a9dc2893032691169d9ccfde0810f22c404))
- *(sync)* Bound remote reads with a push-only mode (#115) ([08d9e92](https://github.com/scbrown/seeds/commit/08d9e929fac8b79978eddc306da43bacde23d25f))

### Fixed

- Derive signing identity on macOS (#109) ([a8e11e4](https://github.com/scbrown/seeds/commit/a8e11e4efe3a703de6a93db640a1ce65790364a4))
- *(remote)* Bound reads and make full-field search explicit (#111) ([0b1332c](https://github.com/scbrown/seeds/commit/0b1332cfb140d4d496ae4f89c6c7d80251db9d11))
- *(remote)* Align summary filters with seed decoding (#112) ([51db9d7](https://github.com/scbrown/seeds/commit/51db9d7a577932ea3d9cde695503cd3619c5bf0d))
- *(remote)* Preserve snapshot fallback for full search (#114) ([467ecc6](https://github.com/scbrown/seeds/commit/467ecc68b57573b0ed9567c6c5794c74798dc4ef))

### Perf

- *(remote)* Narrow list candidates through decoded text predicates (#113) ([f0bb8c4](https://github.com/scbrown/seeds/commit/f0bb8c4b25d42715986cb884488179618dccd7be))

## [0.1.4] - 2026-10-08

### Documentation

- Verify current install and rendered verb links (#105) ([8530757](https://github.com/scbrown/seeds/commit/853075725be6718afef5688043795d2228fcac1d))

### Fixed

- *(remote)* A Codex session sends its own session id as X-Quipu-Session (#107) ([981b91c](https://github.com/scbrown/seeds/commit/981b91cf8f142281b322160cf838b77208ada8be))

## [0.1.3] - 2026-10-08

### Added

- *(remote)* Send structured X-Quipu-* write provenance (#103) ([00c48b5](https://github.com/scbrown/seeds/commit/00c48b5f2a00f75f24124b778d3bb5cdedc48f9d))

## [0.1.2] - 2026-10-08

### Documentation

- Install at seeds-ai-v0.1.1; prebuilt platforms; the shared-server mode is built (#101) ([2e7a0d3](https://github.com/scbrown/seeds/commit/2e7a0d30f14c017b31b1f6c5cd9d1b1eb0278339))

## [0.1.1] - 2026-10-07

### Perf

- *(remote)* Read a graph by subject batches, not one sorted scan ( S1) (#98) ([9581890](https://github.com/scbrown/seeds/commit/95818904e3f3e4e0a5c9831086e8282c28cbafb7))
- *(engine)* Scope per-command remote reads to the items they answer from ( S2) (#100) ([4aa1096](https://github.com/scbrown/seeds/commit/4aa1096b878d79313a13a8977881cda5bffaf287))

## [0.1.0] - 2026-10-07

### Added

- *(model)* Design, acceptance criteria and external ref, br's fields (#74) ([7933c0c](https://github.com/scbrown/seeds/commit/7933c0c79e47f0783a212e367bbfbcfff58a541b))
- *(model)* Due date, estimate and --overdue, br's fields (#75) ([8df7712](https://github.com/scbrown/seeds/commit/8df7712a0905d2437f97ca47a83ed25d58233396))
- *(update)* --check/--uncheck/--add-acceptance, br's in-place checklist edits (#77) ([b1c681b](https://github.com/scbrown/seeds/commit/b1c681b53347f7f7108c48714e3a85a9036abb00))
- *(create)* --slug embeds a normalized slug in the id, br's form (#78) ([01869ad](https://github.com/scbrown/seeds/commit/01869adf7ec90d06a0e0b576a05affdf6828d0b4))
- *(model)* Agent context, br's agent_context field (#79) ([49eff67](https://github.com/scbrown/seeds/commit/49eff672dbd31c93a20943e2c2672262dfa790b1))
- *(model)* --ephemeral seeds in a sibling graph, br's flag (#81) ([d75a622](https://github.com/scbrown/seeds/commit/d75a622c0a52422f0187a6ca74c31c0a12aed62c))
- Add lossless JSONL cutover bridge (#83) ([2153109](https://github.com/scbrown/seeds/commit/21531092f608c86f7cc51f7809588e9b168df028))
- *(remote)* Decide claims from quipu's /update report, name the holder, record the actor (#92) ([03c8d32](https://github.com/scbrown/seeds/commit/03c8d3235d436bcd4593badac316d0e64c1385bd))
- *(sync)* Push a write too large for one request in ordered, resumable batches (#93) ([522a305](https://github.com/scbrown/seeds/commit/522a305212050ea40383498971a4c8d68141ab85))
- *(vocab)* [**breaking**] Write seeds as schema:Action, schema.org first (table v1.1) (#96) ([621da16](https://github.com/scbrown/seeds/commit/621da16d52d667a5db3b0877efd3278207ee558f))

### Documentation

- *(readme)* Caboodle wires the dp bd -> sd alias (#82) ([9790e97](https://github.com/scbrown/seeds/commit/9790e97e28a9f1649eb15d27797274a3a2e90c56))

### Fixed

- Emit native cutover records in br export shape (#84) ([a2665f0](https://github.com/scbrown/seeds/commit/a2665f020b34de59ca61f1e880df4c014629bd1f))
- Persist global comment identities for cutover exports (#85) ([2d01d26](https://github.com/scbrown/seeds/commit/2d01d266618a2583f26b9ee00fe6aa774b7ba259))
- Replace the raw JSON shadow during incremental cutover sync (#86) ([875bcb7](https://github.com/scbrown/seeds/commit/875bcb7ee331eca1441cb7a7a1e8860580c24e6d))
- Canonicalize concurrent label unions for br round trips (#87) ([ead646a](https://github.com/scbrown/seeds/commit/ead646a98a3bfecff5f0344706332822e9ce1d66))
- Retain dependency creation provenance through cutover (#88) ([05cd886](https://github.com/scbrown/seeds/commit/05cd886874d6c769d4a457807940bbc5b498418c))
- Use indexed write snapshots and preserve imported comment slots (#89) ([21495fc](https://github.com/scbrown/seeds/commit/21495fc2e66f004d28d9c270469a6f37ad3d3a15))
- *(sync)* Split a seed's comments past the clause limit into following batches (#95) ([65f41d9](https://github.com/scbrown/seeds/commit/65f41d94a5005ada680f680f6e67f23d919cac0d))
- *(vocab)* Fail closed when the old-vocabulary check cannot complete (#97) ([92749ad](https://github.com/scbrown/seeds/commit/92749ade1971319ac737e07e7a8f9a7b20acf4d2))

### Miscellaneous

- *(parity)* Count --include-templates and dep add --metadata are not applicable (#80) ([946e147](https://github.com/scbrown/seeds/commit/946e1479ffdd5f8b173ccb1b9bfeeae1efc0d9fb))

### Perf

- Use indexed blocking context for claims and cycle checks (#90) ([66d65c2](https://github.com/scbrown/seeds/commit/66d65c2b4540e7197f9e652594ec231a0b39937e))
- *(remote)* Check a write against the items it touches, not the whole graph (#94) ([d1cc6f6](https://github.com/scbrown/seeds/commit/d1cc6f69d84e469ed54cd3d4794449f5a5d44654))

## [0.0.4] - 2026-10-01

### Added

- *(cli)* Br's --session as a claimed write attribution; --labels/--for visible (w3k75d.13) (#62) ([93c453f](https://github.com/scbrown/seeds/commit/93c453f6746c3fd28237bc275bf23eb39d2292a4))
- *(sync)* --dry-run and --status previews that write nothing (#66) ([5d4d50d](https://github.com/scbrown/seeds/commit/5d4d50df79d3ff70dbfee82ab3dd0da6352829aa))
- *(doctor)* --quick and --robot-triage (#67) ([f0254ca](https://github.com/scbrown/seeds/commit/f0254ca2467ed3f140a1f48bfea03842b6c544f2))
- *(info)* --schema, --whats-new and --thanks (#68) ([9f85fda](https://github.com/scbrown/seeds/commit/9f85fda103b05a22eca6f39f118221e833209968))
- *(version)* --check against the latest published release (#69) ([182303c](https://github.com/scbrown/seeds/commit/182303c04e56c85cca3e916dca5e2d197b426f1d))
- *(orphans)* --fix, br's interactive close (#70) ([2616f00](https://github.com/scbrown/seeds/commit/2616f00b4566e0ca350d46c524d50f183df6e216))
- *(update)* Refuse replacing existing text without --force, like br (#71) ([0578b98](https://github.com/scbrown/seeds/commit/0578b9839d2a242be7eb3c7db912f76e7c3a2973))
- *(create)* --file, br's markdown bulk import, in one transaction (#72) ([b34f5f6](https://github.com/scbrown/seeds/commit/b34f5f6083348bd47d5a4f5e74e4f81527037d17))

### Documentation

- *(readme)* Add seeds to the stack table (#65) ([70aafbe](https://github.com/scbrown/seeds/commit/70aafbea91827f28456379b1780e7301c69d7257))

### Fixed

- *(model)* Carry facts this sd does not model through import, sync and renumber (#73) ([5f5b32b](https://github.com/scbrown/seeds/commit/5f5b32b9fdbb6780ebb2c317de79bbdf2bbe52a2))

### Miscellaneous

- *(parity)* 20 br-engine flags not applicable, with reasons (w3k75d.13) (#63) ([0db0541](https://github.com/scbrown/seeds/commit/0db054146a06a0362fcfd033fa73b6243c983dbf))

## [0.0.3] - 2026-10-01

### Added

- *(cli)* Sd label add/remove/list/list-all/rename, in br's shapes (#13) ([68000ec](https://github.com/scbrown/seeds/commit/68000ecedb48f0f5b6ed42712b3b5888447217a0))
- *(cli)* Sd blocked, in br's shape and semantics (#14) ([2ad0ddb](https://github.com/scbrown/seeds/commit/2ad0ddba48b9ff628b11e75461e29b9af4b2b593))
- *(cli)* Sd reopen, defer and undefer, in br's shapes (#15) ([4dad71f](https://github.com/scbrown/seeds/commit/4dad71f1da694adf527889bbce2393116555ba83))
- *(json)* Every write reports its tx, so a script can pin with --at (sd-non.2) (#16) ([cfceb1e](https://github.com/scbrown/seeds/commit/cfceb1e2f24a6d7a3b8aa6130d23208700f0ebe6))
- *(cli)* Sd search, over br's fields with closed hits counted (#19) ([80caa11](https://github.com/scbrown/seeds/commit/80caa11c11feea2f61cb5d8c621838d613f6449d))
- *(cli)* Sd stale, br's untouched-seeds list (#20) ([4cd042e](https://github.com/scbrown/seeds/commit/4cd042e10d915fbe827099871aea1b63cf6bd96d))
- *(create)* --step/--visit make a workflow step's create idempotent (#17) ([083a40f](https://github.com/scbrown/seeds/commit/083a40fde7173ee077d93ec226eee94d897ea244))
- *(close)* --outcome done|abandoned|superseded|failed (#18) ([7248c28](https://github.com/scbrown/seeds/commit/7248c2805a712b43d98fbb00bac84f3afa12e8fd))
- *(cli)* Sd stats, br's summary and breakdowns (#21) ([ca38c8c](https://github.com/scbrown/seeds/commit/ca38c8c1cc31b57a9b841aef8b8ca97ca26ef6a2))
- *(cli)* Sd epic status and close-eligible, as br (#22) ([9439908](https://github.com/scbrown/seeds/commit/94399084029e98c00a6240f3b65fd9661a98e2d9))
- *(cli)* Sd version, where and info, in br's shapes (#23) ([5c88b11](https://github.com/scbrown/seeds/commit/5c88b114bd019f83cc546ea345772b8acda73d2c))
- *(cli)* Sd completions for bash/zsh/fish/powershell/elvish (#24) ([e51bb33](https://github.com/scbrown/seeds/commit/e51bb337fef1f8a43ffcc07be1561ad239fdb658))
- *(cli)* Sd init, which can never re-point a project's ledger (#25) ([31ee8f2](https://github.com/scbrown/seeds/commit/31ee8f25e5d7ae8e4b0013e03825d7d441e27d2e))
- *(json)* List/search/blocked issues carry br's dependent_count (#26) ([4b53a91](https://github.com/scbrown/seeds/commit/4b53a91c9191440a91b8810acb0764d26e1cc7f9))
- *(model)* Owner, a real field with --owner on create and update (#27) ([7348a60](https://github.com/scbrown/seeds/commit/7348a60c25652dbcb46414673f92e4923127e932))
- *(cli)* Sd delete as a tombstone, with wu's three constraints (#28) ([4d4b8d5](https://github.com/scbrown/seeds/commit/4d4b8d5b687c210ff5aed48a7bb11f2c63735f43))
- *(cli)* Sd q, the status alias, and exit-21 pointers for br verbs that live elsewhere (#29) ([af629e1](https://github.com/scbrown/seeds/commit/af629e14dad665bf24a390fd256e668cabef6a6e))
- *(cli)* Sd graph, br's dependents/dependencies walk and components (#30) ([626a5c6](https://github.com/scbrown/seeds/commit/626a5c6c76c2ecefac709fdec965d93a4533ce56))
- *(cli)* Sd history, a seed's transaction history, which names its meaning (#31) ([6a82ebe](https://github.com/scbrown/seeds/commit/6a82ebe557d7285c7740d2267476234e7e892509))
- *(cli)* Sd changelog, closed seeds by type since a date, tag or commit (#32) ([ddf4739](https://github.com/scbrown/seeds/commit/ddf47399de14dc95da01da1084eabfc78291f882))
- *(cli)* Sd config list/get/path, read-only and token-safe (#33) ([37a10c6](https://github.com/scbrown/seeds/commit/37a10c6ef25fcdf8f487437230b3e69c0afd52fe))
- *(cli)* Sd lint, br's template-section warnings (#34) ([5130947](https://github.com/scbrown/seeds/commit/5130947ce97d10f3baf077d74ace15e3448edcbf))
- *(cli)* Sd schema, published from the same tables the contract tests pin (#35) ([c46bd0a](https://github.com/scbrown/seeds/commit/c46bd0a10cf8c0411b10540c971024ed6b2bff8d))
- *(cli)* Sd capabilities, derived from sd's own definitions (#36) ([8b74e6d](https://github.com/scbrown/seeds/commit/8b74e6db01feae61e299ebad2c8122812efcfa2c))
- *(cli)* Sd doctor, read-only ledger and config checks that gate CI (#37) ([f4e2101](https://github.com/scbrown/seeds/commit/f4e2101c2047c8d481c8df7afe9bae756c752a51))
- *(cli)* Sd orphans, open seeds that a git commit mentions (#38) ([88404ae](https://github.com/scbrown/seeds/commit/88404ae2254bf2833b25cc3809b1f57d71a796a4))
- *(cli)* --robot, alias of --json, on every verb (#39) ([1731b27](https://github.com/scbrown/seeds/commit/1731b274b244dcbeb92fa88164cde85c43316567))
- *(cli)* List/search filters, paging, and count shorthands (#41) ([6810a94](https://github.com/scbrown/seeds/commit/6810a949cfbf07654a20f6ba4b769022d98069c1))
- *(cli)* --transition-comment on close, update, defer, undefer, epic close-eligible (#42) ([ff3cfb5](https://github.com/scbrown/seeds/commit/ff3cfb563122c58e0967450cad93245e52c245fd))
- *(remote)* Signed writes to quipu, no bearer on the wire (#40) ([f97a106](https://github.com/scbrown/seeds/commit/f97a1062e6b277c5b153053a8b87c42c35a3eba6))
- *(cli)* Update -t/--set-labels/--parent/--description-file, create --status/--defer (sd-non.3) (#45) ([f7492c5](https://github.com/scbrown/seeds/commit/f7492c50e4504e49e835bf76fb7164a8102afd78))
- *(cli)* Global --format text|json; toon refused, --stats n/a (#46) ([99c00ae](https://github.com/scbrown/seeds/commit/99c00aefbe423a6d54695dd25e3790eabd594cd5))
- *(ready)* --sort, --include-deferred, -r/--recursive and --epic (#48) ([83ba2e3](https://github.com/scbrown/seeds/commit/83ba2e3868a9e7c4727c16a0e792a345b7feb520))
- *(cli)* Global -q/--quiet; --no-color, --verbose, --wrap listed not applicable (#49) ([4ae5e07](https://github.com/scbrown/seeds/commit/4ae5e078f174fc26aaaef8f3cee3ec427a223b2c))
- *(list,search)* --format csv with --fields (#50) ([bf50c3f](https://github.com/scbrown/seeds/commit/bf50c3fff2336688bdeae4b5c36b88e2a1bc3ab5))
- *(attribution)* [**breaking**] --agent-name/--harness/--model recorded as declared claims on the write (#51) ([dff64bb](https://github.com/scbrown/seeds/commit/dff64bbc2351173b9c862bc54e82ed2e78f00b24))
- *(version)* Say "(seeds)" and "tool":"seeds" so sd can be told from chmln/sd (#52) ([bc5ab99](https://github.com/scbrown/seeds/commit/bc5ab99a9a641ef36f56d7d9c92d5099c41327a4))
- *(list,search)* --long, --pretty and --tree text layouts (#53) ([64c1854](https://github.com/scbrown/seeds/commit/64c1854a518768679c1f7e8620787c9605c9040f))
- *(cli)* Dep list -t/--type; comments add --content made visible (#55) ([e2f387d](https://github.com/scbrown/seeds/commit/e2f387db179da3ceec30e205dcf0c31893f50877))
- *(blocked)* --detailed lists each blocker with title, priority and status (#56) ([5c60cca](https://github.com/scbrown/seeds/commit/5c60ccaa6d23820407a09fc0923f1a1aa04e59ed))
- *(delete)* --from-file reads ids; --hard listed not applicable (#57) ([a964e66](https://github.com/scbrown/seeds/commit/a964e66e764af639e55d8d321a8b74292c109e96))
- *(close)* --suggest-next lists the seeds the close fully unblocked (#58) ([e538dcc](https://github.com/scbrown/seeds/commit/e538dcc86d48053a781f4f7b4368139d20bd4967))
- *(config)* List --project / --user show only what that file sets (#59) ([f6e59ab](https://github.com/scbrown/seeds/commit/f6e59abe4017d9ca8511ff0a65f33b81b824c458))
- *(stats)* Recent activity with --activity / --no-activity / --activity-hours (#60) ([9614449](https://github.com/scbrown/seeds/commit/96144491150cb221abccb6c9b9f00c08fc380e6d))

### Documentation

- *(install)* The release recipe names the real seeds-ai-v* tags (#10) ([a085f3c](https://github.com/scbrown/seeds/commit/a085f3c55e796d76071ca3157c1b1128828d5965))
- *(verbs)* [**breaking**] List and search hide deferred seeds by default (#44) ([0cd89cd](https://github.com/scbrown/seeds/commit/0cd89cda99f39743bc61b6fdf8b9583e398296a8))

### Fixed

- *(create)* A remote create says created, not exists (#43) ([e6be6d5](https://github.com/scbrown/seeds/commit/e6be6d5ad44e72956195709f540fcfeb17fe6618))
- *(update)* Reparent refuses an existing parent loop instead of walking it forever (#47) ([83bb7d7](https://github.com/scbrown/seeds/commit/83bb7d74c6c5e6fc2e28b8f08784ec10707dc19a))
- *(cli)* --body is a visible alias on create, update and q (#54) ([8e0387d](https://github.com/scbrown/seeds/commit/8e0387d3b609fa63b0f5948905e6d95b79f398af))
- *(store)* [**breaking**] A write keeps facts this sd does not model, so an older sd never erases newer fields (#61) ([b0962f5](https://github.com/scbrown/seeds/commit/b0962f5e2697572f464d794eccc8402d258d366d))

### Miscellaneous

- *(seeds)* Close sd-p75, release parity landed (seeds-ai v0.0.2) (#11) ([314c2d9](https://github.com/scbrown/seeds/commit/314c2d938eab550aeecba0be7a2c7aa0604ed490))

## [0.0.2] - 2026-09-30

### Added

- Sd verbs on quipu, storage modes (repo-local pendant, remote, sync), wasm core (#2) ([ed5133c](https://github.com/scbrown/seeds/commit/ed5133cd3386fe399ae99811d889e97fd9f68f43))
- *(remote)* Allow_plain_http_hosts, a user-only opt-in to send the token over plain http (#3) ([7b70a60](https://github.com/scbrown/seeds/commit/7b70a6089c0814d0931dc32d5c9bbf4d49ce13d8))

### CI/CD

- Release pipeline with prebuilt sd binaries and crates.io trusted publishing ([835d71f](https://github.com/scbrown/seeds/commit/835d71f387b3946d982e4df0d0b41f19af39c9ed))
- *(release)* Run checksums when build succeeded on dispatch and tag runs ([e0f6783](https://github.com/scbrown/seeds/commit/e0f67839f2088e11f0211b5ad45481c0c1756193))
- *(release)* Release-plz, git-cliff changelog and the book on GitHub Pages (#7) ([8ce9a21](https://github.com/scbrown/seeds/commit/8ce9a2195ad38ac4fe301ff9610fc35d5244117c))

### Documentation

- Use the sd command, document install and the chmln/sd collision ([2d024fd](https://github.com/scbrown/seeds/commit/2d024fd8034e51020f8b16cf0cc5db869c9c5f7e))
- Seeds is the beads replacement and a quipu-stack member (#4) ([64214c8](https://github.com/scbrown/seeds/commit/64214c8a0480f28204b2a8a2b6c5d684592734f6))
- *(changelog)* Seed CHANGELOG.md with cliff's exact header (#9) ([6b1bb4b](https://github.com/scbrown/seeds/commit/6b1bb4b9e634827b24901d67ae55203c21f2125d))

### Fixed

- *(validate)* A blocker that has its own blocker can be added (#6) ([44bef05](https://github.com/scbrown/seeds/commit/44bef055258567d13b59910605d5cb3864255bae))

### Miscellaneous

- Seeds tracks its own backlog in a repo-local pendant (#5) ([7cd7804](https://github.com/scbrown/seeds/commit/7cd7804f79c41d30de0e52c73f8f171cacb8053e))
