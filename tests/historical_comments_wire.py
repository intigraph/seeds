"""Pinned native comments: bounded target family, never a whole-board fallback."""
import json
import os
import pathlib
import subprocess
import tempfile
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

GRAPH = 'https://example.org/project/comments'
ITEM = 'https://seeds.local/item/test-target'
SCHEMA = 'https://schema.org/'
RDF_TYPE = 'http://www.w3.org/1999/02/22-rdf-syntax-ns#type'
TX = 42


def term(value, kind='literal'):
    if kind == 'integer':
        return {'type': 'literal', 'value': str(value),
                'datatype': 'http://www.w3.org/2001/XMLSchema#integer'}
    return {'type': kind, 'value': str(value)}


def seed_facts():
    return [(RDF_TYPE, term(SCHEMA + 'Action', 'uri')),
            (SCHEMA + 'identifier', term('test-target')),
            (SCHEMA + 'name', term('historical target')),
            ('https://seeds.local/ontology/status', term('open')),
            (SCHEMA + 'version', term(1, 'integer'))]


def comment_facts(index, text):
    return [(RDF_TYPE, term(SCHEMA + 'Comment', 'uri')),
            (SCHEMA + 'parentItem', term(ITEM, 'uri')),
            (SCHEMA + 'position', term(index, 'integer')),
            (SCHEMA + 'author', term('https://seeds.local/principal/fixture', 'uri')),
            (SCHEMA + 'text', term(text)),
            (SCHEMA + 'dateCreated', term('2026-01-01T00:00:00Z'))]


def fixture(mode, unrelated):
    requests, errors = [], []
    # The fixture has both later target comments and unrelated families. A
    # broad or unpinned query is refused rather than serving a canned success.
    corpus = {ITEM: seed_facts(), ITEM + '#comment-1': comment_facts(1, 'first'),
              ITEM + '#comment-2': comment_facts(2, 'second'),
              ITEM + '#comment-3': comment_facts(3, 'later')}
    corpus.update({f'https://seeds.local/item/test-noise-{i}': seed_facts()
                   for i in range(unrelated)})

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass

        def reply(self, data, status=200):
            body = json.dumps(data).encode()
            self.send_response(status)
            self.send_header('Content-Length', str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def do_GET(self):
            self.reply({'status': 'ok'})

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
            requests.append(body)
            query = body.get('query', '')
            if self.path != '/query':
                errors.append('unexpected write')
                self.reply({'error': 'no writes'}, 403)
                return
            if query.startswith('SELECT ?probe'):
                self.reply({'results': {'bindings': [{'probe': term('complete')}]},
                            'truncated': False})
                return
            if body.get('tx') != TX or f'<{ITEM}>' not in query or 'COUNT(' in query:
                errors.append('unpinned or unscoped request')
                self.reply({'error': 'whole-board/current fallback forbidden'}, 400)
                return
            family = query.startswith('SELECT ?g ?s ?p ?o')
            if family and mode == 'error':
                self.reply({'error': 'fixture historical refusal'}, 400)
                return
            if family and mode == 'bad-json':
                self.reply({'error': 'incomplete result'})
                return
            ephemeral = mode == 'ephemeral'
            target_graph = GRAPH + '#seeds-ephemeral' if ephemeral else GRAPH
            rows = []
            if f'GRAPH <{target_graph}>' in query and mode != 'missing':
                selected = {ITEM: corpus[ITEM]}
                if family:
                    if SCHEMA + 'parentItem' not in query:
                        errors.append('missing bound parent relation')
                    # Reverse wire order proves result ordering, not wire order.
                    selected[ITEM + '#comment-2'] = corpus[ITEM + '#comment-2']
                    selected[ITEM + '#comment-1'] = corpus[ITEM + '#comment-1']
                for subject, facts in selected.items():
                    for predicate, value in facts:
                        row = {'s': term(subject, 'uri'), 'p': term(predicate, 'uri'), 'o': value}
                        if family:
                            row['g'] = term('1' if ephemeral else '0')
                        rows.append(row)
            if family and mode == 'bad-row':
                rows.append({'g': term('0'), 's': term(ITEM, 'uri')})
            if family and mode == 'foreign-graph':
                rows[0]['g'] = term('2')
            if family and mode == 'ceiling':
                rows = [rows[0]] * 10000
            self.reply({'results': {'bindings': rows},
                        'truncated': family and mode == 'truncated'})

    server = ThreadingHTTPServer(('127.0.0.1', 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        with tempfile.TemporaryDirectory() as home:
            env = {key: value for key, value in os.environ.items()
                   if not key.startswith(('SEEDS_', 'QUIPU_', 'SHANTY_'))}
            env.update(HOME=home, XDG_CONFIG_HOME=home, QUIPU_AGENT='comments-fixture')
            binary = os.environ.get('COMMENTS_SD', str(pathlib.Path(__file__).resolve().parents[1] / 'target/debug/sd'))
            result = subprocess.run([binary, '--quipu', f'http://127.0.0.1:{server.server_port}',
                '--graph', GRAPH, '--at', str(TX), 'comments', 'list', 'test-target', '--json'],
                env=env, capture_output=True, text=True, timeout=30)
    finally:
        server.shutdown()
        server.server_close()
        thread.join()
    assert not errors, (mode, errors, requests, result.stdout, result.stderr)
    assert len(requests) <= 4, (mode, len(requests), requests)
    pinned = [request for request in requests if not request['query'].startswith('SELECT ?probe')]
    assert all(request['tx'] == TX for request in pinned)
    if mode in ('normal', 'ephemeral'):
        assert result.returncode == 0, (mode, result.stdout, result.stderr)
        comments = json.loads(result.stdout)
        assert [(row['id'], row['text']) for row in comments] == [(1, 'first'), (2, 'second')], comments
        assert all(row['issue_id'] == 'test-target' for row in comments)
        assert len(requests) == 4, requests  # preflight, two target graphs, one family
    else:
        assert result.returncode != 0, (mode, result.stdout, result.stderr)
        assert not isinstance(json.loads(result.stdout), list), result.stdout
    return len(requests), len(result.stdout), result.returncode


if __name__ == '__main__':
    for mode in ('normal', 'ephemeral', 'missing', 'truncated', 'ceiling',
                 'error', 'bad-json', 'bad-row', 'foreign-graph'):
        small = fixture(mode, 0)
        large = fixture(mode, 1000)
        assert small == large, (mode, small, large)
        print(f'PASS {mode}: unrelated growth invariant {small}')
