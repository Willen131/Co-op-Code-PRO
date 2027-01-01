# Product analytics

The local build supplies an inert analytics service for existing callers. Its layer takes no network, filesystem or identity service. Client connection requests omit installation and account identifiers.

Keep local diagnostics independent of export configuration. Older settings files and launch environments can contain collector addresses and relay credentials.
