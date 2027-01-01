#!/usr/bin/env bash
# Read-only evidence for an already admitted task. Never enqueue, clone or retry.
set -euo pipefail
: "${CLEARML_API_HOST:?}" "${CLEARML_API_ACCESS_KEY:?}" "${CLEARML_API_SECRET_KEY:?}"
: "${CLEARML_TASK_ID:?from Ventero}" "${VENTERO_ATTEMPT_MARKER:?from Ventero}"
python3 - <<'PY'
import base64, json, os, urllib.request

env = os.environ
host = env['CLEARML_API_HOST'].rstrip('/')
if not host.startswith('https://'):
    raise SystemExit('HTTPS required for ClearML API credentials')
class NoRedirect(urllib.request.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None
opener = urllib.request.build_opener(NoRedirect)
def post(endpoint, auth, payload):
    req = urllib.request.Request(host+'/'+endpoint, data=json.dumps(payload).encode(),
        headers={'Authorization':auth, 'Content-Type':'application/json'})
    with opener.open(req, timeout=10) as response:
        return json.load(response)['data']
keys = env['CLEARML_API_ACCESS_KEY']+':'+env['CLEARML_API_SECRET_KEY']
token = post('auth.login', 'Basic '+base64.b64encode(keys.encode()).decode(), {})['token']
task = post('tasks.get_by_id', 'Bearer '+token, {'task':env['CLEARML_TASK_ID']})['task']
if task['id'] != env['CLEARML_TASK_ID'] or 'ventero_marker:'+env['VENTERO_ATTEMPT_MARKER'] not in task['tags']:
    raise SystemExit('ClearML task does not match the Ventero attempt')
if task['status'] != 'completed':
    raise SystemExit('ClearML completion not confirmed')
print('ClearML confirmed completion for the Ventero attempt. Verify CUDA and deliveries separately.')
PY
