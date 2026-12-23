"""A loopback https file server for lgpl-gate's TLS check.

    python3 -I tls-serve.py <dir> <cert.pem> <key.pem> <port-file>

Serves <dir> on 127.0.0.1 at a free port, which it writes to <port-file>
once it is listening. Runs until killed. Nothing leaves the machine.

Every connection is logged with its TLS outcome: the handshake runs per
connection in its own thread, so a failed one is written to stderr with
OpenSSL's reason (a TLS-wrapped listening socket fails the handshake inside
accept(), where socketserver drops the error without a word).
"""
import functools
import http.server
import os
import ssl
import sys


class Quiet(http.server.SimpleHTTPRequestHandler):
    def log_message(self, fmt, *args):
        sys.stderr.write("tls-serve: " + (fmt % args) + "\n")


class Server(http.server.ThreadingHTTPServer):
    ctx = None

    def finish_request(self, request, client_address):
        peer = "%s:%d" % client_address[:2]
        try:
            tls = self.ctx.wrap_socket(request, server_side=True)
        except (ssl.SSLError, OSError) as e:
            sys.stderr.write("tls-serve: %s: TLS handshake failed: %r\n" % (peer, e))
            return
        sys.stderr.write("tls-serve: %s: %s, %s\n" % (peer, tls.version(), tls.cipher()[0]))
        try:
            super().finish_request(tls, client_address)
        finally:
            tls.close()


def main():
    root, cert, key, port_file = sys.argv[1:5]
    handler = functools.partial(Quiet, directory=root)
    httpd = Server(("127.0.0.1", 0), handler)
    httpd.ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    httpd.ctx.load_cert_chain(cert, key)
    tmp = port_file + ".part"
    with open(tmp, "w") as f:
        f.write(str(httpd.server_address[1]))
    os.replace(tmp, port_file)
    httpd.serve_forever()


if __name__ == "__main__":
    main()
