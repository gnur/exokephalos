; Historical daemon configuration. Do not regenerate from defaults.
(xo-syncd-config
  (schema 1)
  (state-dir "~/custom-server-state")
  (bind "127.0.0.1:19464")
  (oidc-issuer "https://id.example.test")
  (oidc-audience "https://notes.example.test")
  (oidc-client-id "public-client"))
