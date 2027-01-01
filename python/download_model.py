"""Download the RustVoice CTranslate2 model package with a pinned checksum."""

import hashlib
import sys
import urllib.error
import urllib.parse
import urllib.request

SIZE = 819_113_599
SHA256 = "6b8df97c55bcba913f304fd1a366263808dc7a766094a1a6054d0e548e3f19e4"


class HttpsRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        if urllib.parse.urlsplit(newurl).scheme != "https":
            raise ValueError("The model server redirected to a non-HTTPS address.")
        return super().redirect_request(req, fp, code, msg, headers, newurl)


def download(url, output):
    if urllib.parse.urlsplit(url).scheme != "https":
        raise ValueError("The model download requires an HTTPS address.")
    opener = urllib.request.build_opener(HttpsRedirect())
    digest = hashlib.sha256()
    received = 0
    percent = -1
    with opener.open(url, timeout=30) as response, open(output, "xb") as file:
        while chunk := response.read(1024 * 1024):
            received += len(chunk)
            if received > SIZE:
                raise ValueError("The model download is larger than expected.")
            digest.update(chunk)
            file.write(chunk)
            current = received * 100 // SIZE
            if current != percent:
                print(current, flush=True)
                percent = current
    if received != SIZE or digest.hexdigest() != SHA256:
        raise ValueError("The downloaded file failed the model integrity check.")


try:
    download(*sys.argv[1:])
except urllib.error.HTTPError as error:
    print(f"Model download failed (HTTP {error.code}).", flush=True)
    sys.exit(1)
except (OSError, ValueError) as error:
    print(f"Model download failed: {error}", flush=True)
    sys.exit(1)
