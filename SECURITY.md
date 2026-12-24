# Security

Please report vulnerabilities privately through
[GitHub's security advisories](https://github.com/rixcian/pst2mbox/security/advisories/new), not in a public issue.
Do not attach real mailboxes.

Only the latest release receives fixes.

PST files are treated as untrusted input. Of particular interest are files that crash the program, make it use
excessive memory, or make it write outside the chosen output directories. Converted mail is not scanned or cleaned:
attachments are as dangerous as they were in Outlook.
