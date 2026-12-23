# Third-party notices

`third_party/notices/Core.txt` is the complete runtime dependency attribution for the
XCFramework: every Cargo crate linked into the archive and the native engine (QuickJS-ng,
including its Unicode table). `third_party/notices/Core-gzip.txt` is the supplemental
notice for the gzip runtime crates added when answers began arriving gzip-encoded (flate2
1.1.11, crc32fast 1.5.6, miniz_oxide 0.9.1, adler2 2.0.1, simd-adler32 0.3.10); its
sections are also part of Core.txt from the next release on. The sections below name the directly
bundled or patched pieces.

## ureq 2.12.1

`third_party/ureq/` is ureq 2.12.1 (https://github.com/algesten/ureq), distributed under
MIT OR Apache-2.0. It is vendored with one change: `Proxy::connect` sends
`Proxy-Authorization: Basic` with the canonical scheme. The license texts are in
`third_party/ureq/LICENSE-MIT` and `third_party/ureq/LICENSE-APACHE`.

## QuickJS-ng and rquickjs

The core links QuickJS-ng (https://github.com/quickjs-ng/quickjs) through rquickjs 0.15
(https://github.com/DelSkayn/rquickjs) to run the JavaScript solver inside the library. Both
are distributed under the MIT license. The license texts are in
`third_party/notices/quickjs-LICENSE` and `third_party/notices/rquickjs-LICENSE`.

## chunked_transfer

`chunked_transfer` 1.5 (https://github.com/frewsxcv/rust-chunked-transfer), used by ureq, is
distributed under MIT OR Apache-2.0. The license texts are in
`third_party/notices/chunked_transfer-LICENSE-MIT` and
`third_party/notices/chunked_transfer-LICENSE-APACHE`.

The following projects are bundled in `solver-js/`:

## yt-dlp EJS solver

`yt.solver.core.js` and `polyfill.js` are derived from yt-dlp's EJS solver and are distributed
under the Unlicense: https://github.com/yt-dlp/yt-dlp/blob/master/LICENSE

This is free and unencumbered software released into the public domain.

Anyone is free to copy, modify, publish, use, compile, sell, or distribute this software, either
in source code form or as a compiled binary, for any purpose, commercial or non-commercial, and by
any means.

In jurisdictions that recognize copyright laws, the author or authors of this software dedicate
any and all copyright interest in the software to the public domain. We make this dedication for
the benefit of the public at large and to the detriment of our heirs and successors. We intend
this dedication to be an overt act of relinquishment in perpetuity of all present and future
rights to this software under copyright law.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT
NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY,
WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION WITH THE
SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.

For more information, please refer to <http://unlicense.org/>

## meriyah 6.1.4

`meriyah-6.1.4.min.js` is distributed under the ISC license:

Copyright (c) 2019 and later, KFlash and others.

Permission to use, copy, modify, and/or distribute this software for any purpose with or without
fee is hereby granted, provided that the above copyright notice and this permission notice appear
in all copies.

THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES WITH REGARD TO THIS
SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE
AUTHOR BE LIABLE FOR ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN ACTION OF CONTRACT,
NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE
OF THIS SOFTWARE.

## astring 1.9.0

`astring-1.9.0.min.js` is distributed under the MIT license:

Copyright (c) 2015-2023, David Bonnet and contributors.

Permission is hereby granted, free of charge, to any person obtaining a copy of this software and
associated documentation files (the "Software"), to deal in the Software without restriction,
including without limitation the rights to use, copy, modify, merge, publish, distribute,
sublicense, and/or sell copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all copies or
substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR IMPLIED, INCLUDING BUT
NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM,
DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT
OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
