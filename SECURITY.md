# Security policy

## Supported versions

Only the [latest release](https://github.com/PaRaD1SE98/aoide/releases/latest) gets security fixes. Aoide checks for updates once a day and updates in one click, so please make sure you are on the latest version before reporting.

## Reporting a vulnerability

Please **don't open a public issue** for a security problem. Report it privately through GitHub instead:

**[Report a vulnerability](https://github.com/PaRaD1SE98/aoide/security/advisories/new)**

Include what you found, how to reproduce it, the Aoide version and your operating system. Aoide is maintained in spare time: you will usually get a reply within a week, and a fix will be released as soon as it is ready. Once it is out, the advisory will be published, with credit to you if you like.

## What counts

Aoide types into other programs, reads the text around the cursor, and can send audio, transcripts and screenshots to services the user sets up. Things worth reporting include:

- Text, audio or screenshots leaving the computer when the user hasn't set up a service that needs them, or going somewhere other than the service they set up
- Reading the contents of password fields
- API keys or transcripts exposed beyond the user's own settings and log files (`config.json` and `logs/app.log` in Aoide's data folder)
- Ways to make Aoide download or install an update that isn't signed by the project
- Ways for a web page or another program to make Aoide run commands or type text

What a configured LLM or speech recognition service does with the data it receives is up to that service, and is out of scope.
