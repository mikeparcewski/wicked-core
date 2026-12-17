category: fixed
The seat probe no longer reads a version or build number such as `10.0.26100.401` as an HTTP 401/403/429, which marked a healthy Windows shell as an auth failure; it now takes the version from the first non-empty output line. (Refs main CI run 49982982346)
