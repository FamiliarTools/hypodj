"""A loopback https file server for lgpl-gate's TLS check.

    python3 -I tls-serve.py <dir> <cert.pem> <key.pem> <port-file>

Serves <dir> on 127.0.0.1 at a free port, which it writes to <port-file>
once it is listening. Runs until killed. Nothing leaves the machine.
"""
import functools
import http.server
import os
import ssl
import sys


class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, fmt, *args):
        sys.stderr.write("tls-serve: " + (fmt % args) + "\n")


def main():
    root, cert, key, port_file = sys.argv[1:5]
    handler = functools.partial(Quiet, directory=root)
    httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    ctx.load_cert_chain(cert, key)
    httpd.socket = ctx.wrap_socket(httpd.socket, server_side=True)
    tmp = port_file + ".part"
    with open(tmp, "w") as f:
        f.write(str(httpd.server_address[1]))
    os.replace(tmp, port_file)
    httpd.serve_forever()


if __name__ == "__main__":
    main()
