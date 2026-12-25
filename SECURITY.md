# Security

Rhyzen is young software. It has not been audited. Do not use it for banking or
other accounts you cannot afford to lose.

## Reporting a problem

Please report security problems privately, through the repository's "Security"
tab ("Report a vulnerability"), not in a public issue.

## In place

- TLS certificates are always checked (rustls, Mozilla root list). There is no
  option to continue past a bad certificate.
- Same-origin policy, CORS, Content Security Policy, mixed-content blocking.
- Images on secure pages are fetched over HTTPS; HSTS with `includeSubDomains`.
- No third-party cookies; cookie prefix and public-suffix rules; partitioned cache.
- No `Referer` header; `Sec-GPC: 1` asks sites not to sell or share data.
- Public sites cannot load from `localhost` or private IP addresses.
- On Linux, Landlock limits file writes to the profile, `~/Downloads`,
  `~/.cache`, `/tmp` and runtime directories, and limits which programs can run.

## Not in place

- No process isolation: all sites share one process.
- The sandbox does not stop reading your files, using the network, or talking to
  desktop services, so an exploited bug can still do serious harm.
- Website code is compiled to machine code (`RHYZEN_NO_JIT=1` turns the loop
  compiler off; the numeric compiler stays on).
- A host name that resolves to a private address is not blocked.
- HSTS is forgotten when the browser closes; there is no preload list.
- No phishing or malware site list, no automatic updates, no signed releases.
