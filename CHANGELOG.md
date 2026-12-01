# Changelog

## [0.19.1](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.19.0...ruvel-v0.19.1) (2026-12-01)


### Bug Fixes

* **http:** reject chunked size u64 overflow with 400 Bad Request ([d81837e](https://github.com/Stephan-MC/ruvel/commit/d81837e76659dc3c557dc519afaa27c7a7655cb1))

## [0.19.0](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.18.3...ruvel-v0.19.0) (2026-12-01)


### Features

* **routing:** return 204 No Content with Allow for OPTIONS * requests ([88b6469](https://github.com/Stephan-MC/ruvel/commit/88b6469a3b6e98ff59f6825f5799066a1a9e5cf4))

## [0.18.3](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.18.2...ruvel-v0.18.3) (2026-12-01)


### Bug Fixes

* **http:** separate pure HTTP/1.x parsing from server validation and extract http::server ([e56379d](https://github.com/Stephan-MC/ruvel/commit/e56379d58a10184a002b8d24f4d495fc06c51c71))

## [0.18.2](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.18.1...ruvel-v0.18.2) (2026-11-30)


### Bug Fixes

* apply code review fixes across http, routing, container, and config ([df0273e](https://github.com/Stephan-MC/ruvel/commit/df0273e99d1002d58c6bebf509e184fb37e38a79))

## [0.18.1](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.18.0...ruvel-v0.18.1) (2026-11-30)


### Bug Fixes

* **http:** return 400 Bad Request for HTTP/2 PRI connection preface ([aa217be](https://github.com/Stephan-MC/ruvel/commit/aa217be75766df215a7e01d3effe5f551a38fe40))

## [0.18.0](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.17.1...ruvel-v0.18.0) (2026-11-30)


### Features

* **http:** separate REQUEST_LINE_SIZE from REQUEST_HEADER_SIZE and validate request line first ([b5c073b](https://github.com/Stephan-MC/ruvel/commit/b5c073bbaad8b1c02fa15056ba536f709881d35d))


### Bug Fixes

* **http:** return 405 and close connection for non-OPTIONS * targets ([5153797](https://github.com/Stephan-MC/ruvel/commit/515379715c8bdf77aa8fe209d5cd18a74cd52d06))

## [0.17.1](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.17.0...ruvel-v0.17.1) (2026-11-30)


### Bug Fixes

* **http:** reject trailing whitespace before CRLF on chunk-size lines ([c0c71e3](https://github.com/Stephan-MC/ruvel/commit/c0c71e318055e2599898b46ca9528fd0fd59afb8))

## [0.17.0](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.16.0...ruvel-v0.17.0) (2026-11-30)


### Features

* **http:** remove Method::Other and harden HTTP/1.x parser ([fc3c413](https://github.com/Stephan-MC/ruvel/commit/fc3c41335142d15d2c3bf2e028e8205deab96ab0))

## [0.16.0](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.15.0...ruvel-v0.16.0) (2026-11-25)


### Miscellaneous Chores

* release 0.16.0 ([cd6e743](https://github.com/Stephan-MC/ruvel/commit/cd6e7436ca669bfc8adb78e320187da8d4be2003))

## [0.15.0](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.14.0...ruvel-v0.15.0) (2026-11-24)


### Features

* **http:** emit lock-free cached RFC 9110 Date header on responses ([97dcd65](https://github.com/Stephan-MC/ruvel/commit/97dcd6579aab1007db0eb7939fa2e3c52741d88e))


### Performance Improvements

* **http:** replace HTTP/1.x parser with SIMD/SWAR engine and optimize request capture ([d57d4cd](https://github.com/Stephan-MC/ruvel/commit/d57d4cdbfa767e85c3ece429a3248d663cf7d019))

## [0.14.0](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.13.0...ruvel-v0.14.0) (2026-11-22)


### Features

* **application:** Added possibility to enable/disable TCP_NO_DELAY ([0ae5aa5](https://github.com/Stephan-MC/ruvel/commit/0ae5aa53c37ee2b5c4157d5d6a1905a129504784))

## [0.13.0](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.12.1...ruvel-v0.13.0) (2026-11-22)


### Features

* Created files to hold all ruvel's constants ([a6c3c38](https://github.com/Stephan-MC/ruvel/commit/a6c3c38f2affa485e3a86e498c4925041628d3df))
* Optimized request parser ([a989fad](https://github.com/Stephan-MC/ruvel/commit/a989fad2afbaf7bc197f63ea0fcd64cb3949ac96))


### Bug Fixes

* Minor issues ([b63060b](https://github.com/Stephan-MC/ruvel/commit/b63060b430e56d07b246799401d4c589e5b02424))
* **parser:** Removed redudant `Limits struct` ([ea53520](https://github.com/Stephan-MC/ruvel/commit/ea53520cdd310d267fd18835c0318a298f829054))


### Performance Improvements

* **http:** optimize H1 parser hot path with MaybeUninit Head, SSE2 origin target scan, and cold-path outlining ([8c5b5ce](https://github.com/Stephan-MC/ruvel/commit/8c5b5ce62181a85b49f7f460cec6207f8f07c7e9))
* **parser:** Reduce parcing time but ~15% ([dc9124b](https://github.com/Stephan-MC/ruvel/commit/dc9124b9380ad5cd64233115f395d7ec6e7aeec0))
* Provided a single source of truth for system constants. ([c25bad6](https://github.com/Stephan-MC/ruvel/commit/c25bad6687085fab017999ee09ab5a73aa3fca61))

## [0.12.1](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.12.0...ruvel-v0.12.1) (2026-11-21)


### Performance Improvements

* **http:** optimize H1 parser hot path with MaybeUninit Head, SSE2 origin target scan, and cold-path outlining ([12b2919](https://github.com/Stephan-MC/ruvel/commit/12b2919d5f91ca1f38e29179e93124a69c149f3b))
* **parser:** Reduce parcing time but ~15% ([de4337f](https://github.com/Stephan-MC/ruvel/commit/de4337fd20daaf61929d1f98b1dbde8d9f580238))

## [0.12.0](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.11.1...ruvel-v0.12.0) (2026-11-21)


### Features

* Optimized request parser ([dc46622](https://github.com/Stephan-MC/ruvel/commit/dc46622d5c770f67393817f118d5706571be8561))


### Bug Fixes

* Minor issues ([f3f9ce8](https://github.com/Stephan-MC/ruvel/commit/f3f9ce8cc412ea95960b8d2e7a938606c434c2ce))

## [0.11.1](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.11.0...ruvel-v0.11.1) (2026-11-19)


### Bug Fixes

* **request:** added function to retrieve all headers on the request ([26f07c1](https://github.com/Stephan-MC/ruvel/commit/26f07c15de619d4696578a9047ca2a69430927f6))

## [0.11.0](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.10.1...ruvel-v0.11.0) (2026-11-19)


### Features

* **http:** integrate H1 parser via Request::capture and remove httparse ([398272f](https://github.com/Stephan-MC/ruvel/commit/398272fe63cdbd0afc492bc90daa8f76b45837ca))
* Implemented custom HTTP/1.x parser ([f6ea41b](https://github.com/Stephan-MC/ruvel/commit/f6ea41b850e8eb3c29ffa20e273117c03a594533))
* Implemented Custom parser with Audit ([688dc7c](https://github.com/Stephan-MC/ruvel/commit/688dc7c6b0cb6993f28fd0eb2f2df8579a4bb4da))
* User's can now set request/response sizes via the RV_*_BUFFER_SIZE env vars ([9592090](https://github.com/Stephan-MC/ruvel/commit/95920900b3a25dad99949543cb81eb0e0a58144a))


### Bug Fixes

* Moved http methods to a separate module. ([be87517](https://github.com/Stephan-MC/ruvel/commit/be8751745612205c330c123e361b859b777b8454))
* Moved http methods to a separate module. ([578ea85](https://github.com/Stephan-MC/ruvel/commit/578ea858c6e0f5092a8a04a8eef6081d045b9453))

## [0.10.1](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.10.0...ruvel-v0.10.1) (2026-11-15)


### Bug Fixes

* Fixed issue with TCP fragmentation errors ([43383ca](https://github.com/Stephan-MC/ruvel/commit/43383ca828a7c1740323d9f6e67839332c8ccfd0))

## [0.10.0](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.9.1...ruvel-v0.10.0) (2026-11-15)


### Features

* Added support for Exhaustive TCP fragmentation ([e34070e](https://github.com/Stephan-MC/ruvel/commit/e34070e38192fe2d8d60c9d222cff811181a837d))

## [0.9.1](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.9.0...ruvel-v0.9.1) (2026-11-14)


### Bug Fixes

* Adjusted release-please typo ([981aa11](https://github.com/Stephan-MC/ruvel/commit/981aa1150e76dee70407100465c057ded9bfe942))
* Release please now updates version in Application Struct ([2d38579](https://github.com/Stephan-MC/ruvel/commit/2d38579d6a90e24c7a15282a84a5aa419635f9e0))

## [0.9.0](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.8.0...ruvel-v0.9.0) (2026-11-14)


### Features

* **http,foundation:** support chunked transfer encoding and 400 response on parse errors ([9801af1](https://github.com/Stephan-MC/ruvel/commit/9801af10595d3a36a199d2ef4825f035c23c900c))

## [0.8.0](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.7.2...ruvel-v0.8.0) (2026-11-14)


### Features

* **http,routing:** add HEAD, OPTIONS, TRACE, and CONNECT request methods ([c262cc3](https://github.com/Stephan-MC/ruvel/commit/c262cc30d5002c09bb1c7e2c26c5f46970ac5c39))
* **http:** add Request::input and typed input accessors ([664d3c6](https://github.com/Stephan-MC/ruvel/commit/664d3c60a24c6ccb7aaa7718badbb4a75a7197a8))

## [0.7.2](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.7.1...ruvel-v0.7.2) (2026-11-13)


### Performance Improvements

* **http,foundation,routing:** optimize HTTP parsing, response construction, and read loop ([2c96d1b](https://github.com/Stephan-MC/ruvel/commit/2c96d1b5b10f9f02425cdeeb65721bac860b48d8))

## [0.7.1](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.7.0...ruvel-v0.7.1) (2026-11-13)


### Bug Fixes

* **routing:** remove api_resource numeric-id constraint workaround ([77f1453](https://github.com/Stephan-MC/ruvel/commit/77f1453957fa0f3b4675769222a2c0fa8d66fd3f))


### Performance Improvements

* **routing,http,pipeline:** optimize router dispatch and middleware hot path ([558217d](https://github.com/Stephan-MC/ruvel/commit/558217de39f4197732d483106246780a5792387c))

## [0.7.0](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.6.0...ruvel-v0.7.0) (2026-11-12)


### Features

* **routing:** Added a resource Registrar for registring Resource routes ([c751b46](https://github.com/Stephan-MC/ruvel/commit/c751b46fbfaa45e7fa8a4b2e8256c08f45d369f5))

## [0.6.0](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.5.0...ruvel-v0.6.0) (2026-11-12)


### Features

* Added RoutingServiceProvider ([7103651](https://github.com/Stephan-MC/ruvel/commit/7103651281f4670f2c05dcb8b8f0227a06226503))
* **configuration:** implement Routing builder and update with_routing callback ([2e68bda](https://github.com/Stephan-MC/ruvel/commit/2e68bda9a24be4aa9165e9fb9972af20a650fc46))


### Bug Fixes

* Adjusted single registration for RoutingServiceProvider ([4fc5435](https://github.com/Stephan-MC/ruvel/commit/4fc54352333d34e7ceeb0d34aefaaaf9efec9a01))
* Fix http::Kernel container binding to used already bound router instance from container ([eb5f1dd](https://github.com/Stephan-MC/ruvel/commit/eb5f1dd6574bab8f412155eb547079040baa13e2))

## [0.5.0](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.4.0...ruvel-v0.5.0) (2026-11-11)


### Features

* Added support for dynamic routing ([5d8e3ce](https://github.com/Stephan-MC/ruvel/commit/5d8e3ce2c657e7597ab85a020d235a9d8b95d673))
* **database:** implement Eloquent models and base providers ([c7b71e9](https://github.com/Stephan-MC/ruvel/commit/c7b71e9a78a6a7b7fb04588d468835d43081bd16))
* **database:** implement Eloquent-style models ([d19f3ff](https://github.com/Stephan-MC/ruvel/commit/d19f3ff7e9f203c9bcf5cddcf0cb0a384be9a64a))
* implement crate::pipeline module for onion layer ([d29a253](https://github.com/Stephan-MC/ruvel/commit/d29a2538e0da7c59fb0423ad9d93bdea80dd7135))
* implement pipeline onion layer with Pipeable contract ([7672e2d](https://github.com/Stephan-MC/ruvel/commit/7672e2dc008706a2081811f65b54c18742f5db7a))
* Implemented Middleware ([286c17a](https://github.com/Stephan-MC/ruvel/commit/286c17a011be133c1444428cd098ead2c049ad8a))
* optimize onion pipeline and decouple Next from pipes ([aa55c7e](https://github.com/Stephan-MC/ruvel/commit/aa55c7e8a46b7d4329c5ca93a65eecac5b6fd443))
* **pipeline:** add prepend, append, is_empty, and Clone to Pipeline ([a2c5ce0](https://github.com/Stephan-MC/ruvel/commit/a2c5ce0c6414cfe16bfea8917af78c887f5910c1))
* **routing:** introduce RouteRegistrar trait and unify PendingRouteRegistrar ([5280fcf](https://github.com/Stephan-MC/ruvel/commit/5280fcf1a4615a9232ace7e1426cd670c173455d))
* split pipeline and pipe implementations into separate files ([1e96e22](https://github.com/Stephan-MC/ruvel/commit/1e96e22f8548b3ad52d42ebd116906fc97c3d164))
* Updated memory allocations during keep-alive to tripple throughput ([3be46bb](https://github.com/Stephan-MC/ruvel/commit/3be46bb61adc6db3357a050d8b951211a46a0c55))
* Updated memory allocations during keep-alive to tripple throughput ([7cab6b6](https://github.com/Stephan-MC/ruvel/commit/7cab6b644c3e2871b67606d6e97d5b393f79f9e9))


### Bug Fixes

* Added release-please to enable automatic releases ([f860c0d](https://github.com/Stephan-MC/ruvel/commit/f860c0df63d1f22fc900c3001d21dfc31d98c0b7))
* Added release-please-token to ci ([7320ab9](https://github.com/Stephan-MC/ruvel/commit/7320ab9ff8437b34c9acc4b98f98cab158df9962))
* Address controller async-based warnings on terminal when running server ([12eb15c](https://github.com/Stephan-MC/ruvel/commit/12eb15cc719ab0dd1a13a1497f0a49c4d0fba9ef))
* Address issue with kernel not handling requests ([abfecd2](https://github.com/Stephan-MC/ruvel/commit/abfecd2eeea39b0641e3594d51cfc4c2690308c1))
* Bumped to v0.1.4 ([4bf60e4](https://github.com/Stephan-MC/ruvel/commit/4bf60e445d8a16c78d29031bb62ab51d7d359c68))
* Bumped to v0.1.4 ([ac4adab](https://github.com/Stephan-MC/ruvel/commit/ac4adab00677c115871fdb6240c77e0fa86e521f))
* Bumped to verison 0.1.2 ([82f83e4](https://github.com/Stephan-MC/ruvel/commit/82f83e4d074bfc2499ead24b69da217aaef60a00))
* Bumped to verison 0.1.2 ([354422b](https://github.com/Stephan-MC/ruvel/commit/354422b3f684f4094a33a73246aae765ba517b2b))
* Little formatting tweaks. ([29e203f](https://github.com/Stephan-MC/ruvel/commit/29e203f6a839a54f874a31bfe30636479e169a9c))
* Moved middleware into a separate path ([7836416](https://github.com/Stephan-MC/ruvel/commit/7836416e3e6381dcde49766fd04f6efb440fec66))
* Moved middleware into a separate path ([7e72286](https://github.com/Stephan-MC/ruvel/commit/7e7228639de2d6960e5e760796384047db844405))
* Removed cargo-workspace plugin from release-please-config ([5417990](https://github.com/Stephan-MC/ruvel/commit/54179900d28745141f86263041d08ab555d028ef))
* Removed duplicate imports ([1f0f58f](https://github.com/Stephan-MC/ruvel/commit/1f0f58f05f231cccdaa743f291a8c5ee7e75e93f))
* Removed unnecessary lines from release-please-configs ([2a07bf6](https://github.com/Stephan-MC/ruvel/commit/2a07bf653630cba7674d9ea54d6f82095fb16e9e))
* Renamed package release key ([432480e](https://github.com/Stephan-MC/ruvel/commit/432480ec6d0f2c7a45aa3e40281e20b9e53daf52))
* Request::Method now implements the Display trait ([c311a6b](https://github.com/Stephan-MC/ruvel/commit/c311a6b8a8077921cc6e271faabe79d807c8f4e9))
* resolve kernel merge conflict and http re-exports ([9578c5d](https://github.com/Stephan-MC/ruvel/commit/9578c5dd90a4ee589b65282a427cd3e4f2fffa84))
* **routing:** normalize trailing slashes on route registration and dispatch ([741bfd7](https://github.com/Stephan-MC/ruvel/commit/741bfd7a8aefeb79f51b199f827852b3209c0fb1))
* spawn tokio process in keep-alive mode ([f7d1e09](https://github.com/Stephan-MC/ruvel/commit/f7d1e09b86cd49c8c1effbbed9912d0f54a71733))
* Updated the request header to support specific types of data ([b5b586b](https://github.com/Stephan-MC/ruvel/commit/b5b586ba35d9594244dba8686b22452e36918d8c))


### Performance Improvements

* optimize throughput, memory allocation, and pipelining ([d483e7a](https://github.com/Stephan-MC/ruvel/commit/d483e7a1d89933c17e2f73ea89734de2aa42d2f8))

## [0.4.0](https://github.com/Stephan-MC/ruvel/compare/ruvel-app-v0.3.0...ruvel-app-v0.4.0) (2026-11-09)


### Features

* implement crate::pipeline module for onion layer ([d29a253](https://github.com/Stephan-MC/ruvel/commit/d29a2538e0da7c59fb0423ad9d93bdea80dd7135))
* implement pipeline onion layer with Pipeable contract ([7672e2d](https://github.com/Stephan-MC/ruvel/commit/7672e2dc008706a2081811f65b54c18742f5db7a))
* optimize onion pipeline and decouple Next from pipes ([aa55c7e](https://github.com/Stephan-MC/ruvel/commit/aa55c7e8a46b7d4329c5ca93a65eecac5b6fd443))
* split pipeline and pipe implementations into separate files ([1e96e22](https://github.com/Stephan-MC/ruvel/commit/1e96e22f8548b3ad52d42ebd116906fc97c3d164))


### Bug Fixes

* Little formatting tweaks. ([29e203f](https://github.com/Stephan-MC/ruvel/commit/29e203f6a839a54f874a31bfe30636479e169a9c))
* Moved middleware into a separate path ([7836416](https://github.com/Stephan-MC/ruvel/commit/7836416e3e6381dcde49766fd04f6efb440fec66))
* Moved middleware into a separate path ([7e72286](https://github.com/Stephan-MC/ruvel/commit/7e7228639de2d6960e5e760796384047db844405))
* Removed duplicate imports ([1f0f58f](https://github.com/Stephan-MC/ruvel/commit/1f0f58f05f231cccdaa743f291a8c5ee7e75e93f))
* resolve kernel merge conflict and http re-exports ([9578c5d](https://github.com/Stephan-MC/ruvel/commit/9578c5dd90a4ee589b65282a427cd3e4f2fffa84))

## [0.3.0](https://github.com/Stephan-MC/ruvel/compare/ruvel-app-v0.2.0...ruvel-app-v0.3.0) (2026-11-07)


### Features

* Added support for dynamic routing ([5d8e3ce](https://github.com/Stephan-MC/ruvel/commit/5d8e3ce2c657e7597ab85a020d235a9d8b95d673))
* Implemented Middleware ([286c17a](https://github.com/Stephan-MC/ruvel/commit/286c17a011be133c1444428cd098ead2c049ad8a))
* Updated memory allocations during keep-alive to tripple throughput ([3be46bb](https://github.com/Stephan-MC/ruvel/commit/3be46bb61adc6db3357a050d8b951211a46a0c55))
* Updated memory allocations during keep-alive to tripple throughput ([7cab6b6](https://github.com/Stephan-MC/ruvel/commit/7cab6b644c3e2871b67606d6e97d5b393f79f9e9))


### Bug Fixes

* Added release-please to enable automatic releases ([f860c0d](https://github.com/Stephan-MC/ruvel/commit/f860c0df63d1f22fc900c3001d21dfc31d98c0b7))
* Added release-please-token to ci ([7320ab9](https://github.com/Stephan-MC/ruvel/commit/7320ab9ff8437b34c9acc4b98f98cab158df9962))
* Address controller async-based warnings on terminal when running server ([12eb15c](https://github.com/Stephan-MC/ruvel/commit/12eb15cc719ab0dd1a13a1497f0a49c4d0fba9ef))
* Address issue with kernel not handling requests ([abfecd2](https://github.com/Stephan-MC/ruvel/commit/abfecd2eeea39b0641e3594d51cfc4c2690308c1))
* Bumped to v0.1.4 ([4bf60e4](https://github.com/Stephan-MC/ruvel/commit/4bf60e445d8a16c78d29031bb62ab51d7d359c68))
* Bumped to v0.1.4 ([ac4adab](https://github.com/Stephan-MC/ruvel/commit/ac4adab00677c115871fdb6240c77e0fa86e521f))
* Bumped to verison 0.1.2 ([82f83e4](https://github.com/Stephan-MC/ruvel/commit/82f83e4d074bfc2499ead24b69da217aaef60a00))
* Bumped to verison 0.1.2 ([354422b](https://github.com/Stephan-MC/ruvel/commit/354422b3f684f4094a33a73246aae765ba517b2b))
* Removed cargo-workspace plugin from release-please-config ([5417990](https://github.com/Stephan-MC/ruvel/commit/54179900d28745141f86263041d08ab555d028ef))
* Removed unnecessary lines from release-please-configs ([2a07bf6](https://github.com/Stephan-MC/ruvel/commit/2a07bf653630cba7674d9ea54d6f82095fb16e9e))
* spawn tokio process in keep-alive mode ([f7d1e09](https://github.com/Stephan-MC/ruvel/commit/f7d1e09b86cd49c8c1effbbed9912d0f54a71733))


### Performance Improvements

* optimize throughput, memory allocation, and pipelining ([d483e7a](https://github.com/Stephan-MC/ruvel/commit/d483e7a1d89933c17e2f73ea89734de2aa42d2f8))

## [0.2.0](https://github.com/Stephan-MC/ruvel/compare/ruvel-v0.1.4...ruvel-v0.2.0) (2026-11-06)


### Features

* Added support for dynamic routing ([5d8e3ce](https://github.com/Stephan-MC/ruvel/commit/5d8e3ce2c657e7597ab85a020d235a9d8b95d673))
* Implemented Middleware ([286c17a](https://github.com/Stephan-MC/ruvel/commit/286c17a011be133c1444428cd098ead2c049ad8a))
* Updated memory allocations during keep-alive to tripple throughput ([3be46bb](https://github.com/Stephan-MC/ruvel/commit/3be46bb61adc6db3357a050d8b951211a46a0c55))
* Updated memory allocations during keep-alive to tripple throughput ([7cab6b6](https://github.com/Stephan-MC/ruvel/commit/7cab6b644c3e2871b67606d6e97d5b393f79f9e9))


### Bug Fixes

* Added release-please to enable automatic releases ([f860c0d](https://github.com/Stephan-MC/ruvel/commit/f860c0df63d1f22fc900c3001d21dfc31d98c0b7))
* Added release-please-token to ci ([7320ab9](https://github.com/Stephan-MC/ruvel/commit/7320ab9ff8437b34c9acc4b98f98cab158df9962))
* Address controller async-based warnings on terminal when running server ([12eb15c](https://github.com/Stephan-MC/ruvel/commit/12eb15cc719ab0dd1a13a1497f0a49c4d0fba9ef))
* Bumped to v0.1.4 ([4bf60e4](https://github.com/Stephan-MC/ruvel/commit/4bf60e445d8a16c78d29031bb62ab51d7d359c68))
* Bumped to v0.1.4 ([ac4adab](https://github.com/Stephan-MC/ruvel/commit/ac4adab00677c115871fdb6240c77e0fa86e521f))
* Bumped to verison 0.1.2 ([82f83e4](https://github.com/Stephan-MC/ruvel/commit/82f83e4d074bfc2499ead24b69da217aaef60a00))
* Bumped to verison 0.1.2 ([354422b](https://github.com/Stephan-MC/ruvel/commit/354422b3f684f4094a33a73246aae765ba517b2b))
* Removed cargo-workspace plugin from release-please-config ([5417990](https://github.com/Stephan-MC/ruvel/commit/54179900d28745141f86263041d08ab555d028ef))
* Removed unnecessary lines from release-please-configs ([2a07bf6](https://github.com/Stephan-MC/ruvel/commit/2a07bf653630cba7674d9ea54d6f82095fb16e9e))
* spawn tokio process in keep-alive mode ([f7d1e09](https://github.com/Stephan-MC/ruvel/commit/f7d1e09b86cd49c8c1effbbed9912d0f54a71733))


### Performance Improvements

* optimize throughput, memory allocation, and pipelining ([d483e7a](https://github.com/Stephan-MC/ruvel/commit/d483e7a1d89933c17e2f73ea89734de2aa42d2f8))
