# Security

`pdfmd` parses untrusted PDF input. A hostile file exercises the xref
reader, the DEFLATE decoder, font and CMap parsing, and the
content-stream interpreter. Crashes, memory-safety bugs, and
pathological resource use on untrusted input are security issues.

## Reporting

Report vulnerabilities privately through
[GitHub private vulnerability reporting](https://github.com/colesmcintosh/pdfmd/security/advisories/new).

Do not open a public issue or pull request for a security report.

There is no bug bounty. Fixes ship in a normal release once a patch
is ready. Only the latest tagged release is maintained.
