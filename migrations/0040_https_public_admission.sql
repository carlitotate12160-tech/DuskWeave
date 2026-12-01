-- DW-M1-PUBLIC-HTTPS-ADMISSION-R1: forward public HTTPS campaign admission over 0039.
-- Extends execution.live_qualifications closed profile/purpose/global-resolver constraints
-- and replaces exactly the nine admission/qualification/publication identity functions.
-- Public effect reservation and launcher admission remain closed.
BEGIN;

-- 1. Extend execution.live_qualifications for autonomous-https-genai-live-v1 / LIVE
--    while preserving exact LAB pinning (192.0.2.53) and global IPv4 for LIVE.
ALTER TABLE execution.live_qualifications
    DROP CONSTRAINT live_qualifications_run_profile_check,
    DROP CONSTRAINT live_qualifications_purpose_pair_check,
    ADD CONSTRAINT live_qualifications_run_profile_check
        CHECK (run_profile IN (
            'autonomous-dns-genai-live-v1',
            'autonomous-dns-genai-lab-v1',
            'autonomous-https-genai-lab-v1',
            'autonomous-https-genai-live-v1'
        )),
    ADD CONSTRAINT live_qualifications_purpose_pair_check
        CHECK ((run_profile, purpose) IN (
            ('autonomous-dns-genai-live-v1', 'LIVE'),
            ('autonomous-dns-genai-lab-v1', 'LAB'),
            ('autonomous-https-genai-lab-v1', 'HTTPS_LOOP_LAB'),
            ('autonomous-https-genai-live-v1', 'LIVE')
        )),
    ADD CONSTRAINT live_qualifications_live_resolver_global_check
        CHECK (
            purpose <> 'LIVE'
            OR NOT (
                resolver_ipv4 <<= '0.0.0.0/8'::inet
                OR resolver_ipv4 <<= '10.0.0.0/8'::inet
                OR resolver_ipv4 <<= '100.64.0.0/10'::inet
                OR resolver_ipv4 <<= '127.0.0.0/8'::inet
                OR resolver_ipv4 <<= '169.254.0.0/16'::inet
                OR resolver_ipv4 <<= '172.16.0.0/12'::inet
                OR resolver_ipv4 <<= '192.0.0.0/24'::inet
                OR resolver_ipv4 <<= '192.0.2.0/24'::inet
                OR resolver_ipv4 <<= '192.31.196.0/24'::inet
                OR resolver_ipv4 <<= '192.52.193.0/24'::inet
                OR resolver_ipv4 <<= '192.88.99.0/24'::inet
                OR resolver_ipv4 <<= '192.168.0.0/16'::inet
                OR resolver_ipv4 <<= '192.175.48.0/24'::inet
                OR resolver_ipv4 <<= '198.18.0.0/15'::inet
                OR resolver_ipv4 <<= '198.51.100.0/24'::inet
                OR resolver_ipv4 <<= '203.0.113.0/24'::inet
                OR resolver_ipv4 <<= '224.0.0.0/3'::inet
            )
        );

-- 2. execution.inference_profile_matches(jsonb) from actual 0039 + closed public HTTPS branch.
CREATE OR REPLACE FUNCTION execution.inference_profile_matches(p jsonb) RETURNS boolean
LANGUAGE sql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(CASE WHEN p->>'version' = 'm1_inference_permission_v6' THEN
        (p->>'profile', p->>'recipient') IN (
            ('deepseek-genai-responses-low-v1', 'https://api.deepseek.com/responses'),
            ('deepseek-genai-v4-pro-low-v1', 'https://api.deepseek.com/responses'),
            ('deepseek-genai-v4-pro-low-v2', 'https://api.deepseek.com/responses'),
            ('fixture-genai-responses-v1', 'http://127.0.0.1:18083/responses')
        )
        AND jsonb_typeof(p#>'{operation_limits,request_bytes}') = 'number'
        AND p#>>'{operation_limits,request_bytes}' = '16384'
        AND (p->>'run_profile', p->>'execution_mode') IN (('autonomous-dns-genai-live-v1', 'live'), ('autonomous-dns-genai-lab-v1', 'live'))
        AND (p->>'profile' IN ('deepseek-genai-responses-low-v1', 'deepseek-genai-v4-pro-low-v1', 'deepseek-genai-v4-pro-low-v2')) = (p->>'run_profile' = 'autonomous-dns-genai-live-v1')
        AND p->'field_classes' ?& ARRAY['admitted_campaign_decision_feedback', 'admitted_repair_fields_codes']
        AND jsonb_typeof(p->'live_binding') = 'object'
        AND (p->'live_binding') - ARRAY['qualification_ref', 'release_sha256', 'resolver_ipv4'] = '{}'::jsonb
        AND (p#>>'{live_binding,qualification_ref}')::uuid <> '00000000-0000-0000-0000-000000000000'::uuid
        AND p#>>'{live_binding,release_sha256}' ~ '^[0-9a-f]{64}$'
        AND host((p#>>'{live_binding,resolver_ipv4}')::inet) = p#>>'{live_binding,resolver_ipv4}'
        AND family((p#>>'{live_binding,resolver_ipv4}')::inet) = 4
        AND (p->>'run_profile' = 'autonomous-dns-genai-lab-v1') = (p#>>'{live_binding,resolver_ipv4}' = '192.0.2.53')
        AND NOT EXISTS (
            SELECT 1 FROM (VALUES
                ('output_tokens_per_call', CASE WHEN p->>'profile' = 'deepseek-genai-v4-pro-low-v2' THEN 8192 ELSE 4096 END),
                ('decision_wall_time_ms', CASE WHEN p->>'profile' = 'deepseek-genai-v4-pro-low-v2' THEN 249000 ELSE 129000 END),
                ('per_call_wall_time_ms', CASE WHEN p->>'profile' = 'deepseek-genai-v4-pro-low-v2' THEN 122000 ELSE 62000 END),
                ('soft_completion_ms', CASE WHEN p->>'profile' = 'deepseek-genai-v4-pro-low-v2' THEN 120000 ELSE 60000 END),
                ('shared_wall_time_ms', CASE WHEN p->>'profile' = 'deepseek-genai-v4-pro-low-v2' THEN 244000 ELSE 124000 END),
                ('phase_wall_time_ms', CASE WHEN p->>'profile' = 'deepseek-genai-v4-pro-low-v2' THEN 254000 ELSE 134000 END),
                ('cancel_grace_ms', 2000), ('accounting_window_ms', 3000)
            ) b(k, v)
            WHERE jsonb_typeof(p->'operation_limits'->b.k) IS DISTINCT FROM 'number'
               OR p->'operation_limits'->>b.k IS DISTINCT FROM b.v::text
        )
    WHEN p->>'version' = 'm1_inference_permission_v5' THEN
        (p->>'profile', p->>'recipient') IN (
            ('deepseek-genai-responses-low-v1', 'https://api.deepseek.com/responses'),
            ('deepseek-genai-v4-pro-low-v1', 'https://api.deepseek.com/responses'),
            ('deepseek-genai-v4-pro-low-v2', 'https://api.deepseek.com/responses'),
            ('fixture-genai-responses-v1', 'http://127.0.0.1:18083/responses'),
            ('fixture-genai-v4-pro-low-v2', 'http://127.0.0.1:18083/responses')
        )
        AND jsonb_typeof(p#>'{operation_limits,request_bytes}') = 'number'
        AND p#>>'{operation_limits,request_bytes}' = '16384'
        AND (p->>'run_profile', p->>'execution_mode') = ('autonomous-dns-fixture-v2', 'controlled_fixture')
        AND p->'field_classes' ?& ARRAY['admitted_campaign_decision_feedback', 'admitted_repair_fields_codes']
        AND NOT EXISTS (
            SELECT 1 FROM (VALUES
                ('output_tokens_per_call', CASE WHEN p->>'profile' IN ('deepseek-genai-v4-pro-low-v2', 'fixture-genai-v4-pro-low-v2') THEN 8192 ELSE 4096 END),
                ('decision_wall_time_ms', CASE WHEN p->>'profile' IN ('deepseek-genai-v4-pro-low-v2', 'fixture-genai-v4-pro-low-v2') THEN 249000 ELSE 129000 END),
                ('per_call_wall_time_ms', CASE WHEN p->>'profile' IN ('deepseek-genai-v4-pro-low-v2', 'fixture-genai-v4-pro-low-v2') THEN 122000 ELSE 62000 END),
                ('soft_completion_ms', CASE WHEN p->>'profile' IN ('deepseek-genai-v4-pro-low-v2', 'fixture-genai-v4-pro-low-v2') THEN 120000 ELSE 60000 END),
                ('shared_wall_time_ms', CASE WHEN p->>'profile' IN ('deepseek-genai-v4-pro-low-v2', 'fixture-genai-v4-pro-low-v2') THEN 244000 ELSE 124000 END),
                ('phase_wall_time_ms', CASE WHEN p->>'profile' IN ('deepseek-genai-v4-pro-low-v2', 'fixture-genai-v4-pro-low-v2') THEN 254000 ELSE 134000 END),
                ('cancel_grace_ms', 2000), ('accounting_window_ms', 3000)
            ) b(k, v)
            WHERE jsonb_typeof(p->'operation_limits'->b.k) IS DISTINCT FROM 'number'
               OR p->'operation_limits'->>b.k IS DISTINCT FROM b.v::text
        )
    WHEN p->>'version' = 'm1_https_loop_v1' THEN
        jsonb_typeof(p#>'{operation_limits,request_bytes}') = 'number'
        AND p#>>'{operation_limits,request_bytes}' = '16384'
        AND p->'field_classes' ?& ARRAY['admitted_campaign_decision_feedback', 'admitted_repair_fields_codes']
        AND NOT (p ? 'qualification_purpose')
        AND (
            ((p->>'run_profile', p->>'execution_mode') = ('m1_https_loop_v1', 'controlled_fixture')
                AND (p->>'profile', p->>'recipient') IN (
                    ('fixture-genai-v4-pro-low-v2', 'http://127.0.0.1:18083/responses'),
                    ('deepseek-genai-v4-pro-low-v2', 'https://api.deepseek.com/responses')
                )
                AND NOT (p ? 'live_binding'))
            OR ((p->>'run_profile', p->>'execution_mode') = ('autonomous-https-genai-lab-v1', 'live')
                AND (p->>'profile', p->>'recipient') = ('fixture-genai-v4-pro-low-v2', 'http://127.0.0.1:18083/responses')
                AND jsonb_typeof(p->'live_binding') = 'object'
                AND (p->'live_binding') - ARRAY['qualification_ref', 'release_sha256', 'resolver_ipv4'] = '{}'::jsonb
                AND CASE
                    WHEN p#>>'{live_binding,qualification_ref}' ~ '^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$'
                    THEN (p#>>'{live_binding,qualification_ref}')::uuid <> '00000000-0000-0000-0000-000000000000'::uuid
                    ELSE false
                END
                AND p#>>'{live_binding,release_sha256}' ~ '^[0-9a-f]{64}$'
                AND p#>>'{live_binding,resolver_ipv4}' = '192.0.2.53')
            OR ((p->>'run_profile', p->>'execution_mode') = ('autonomous-https-genai-live-v1', 'live')
                AND (p->>'profile', p->>'recipient') = ('deepseek-genai-v4-pro-low-v2', 'https://api.deepseek.com/responses')
                AND jsonb_typeof(p->'live_binding') = 'object'
                AND (p->'live_binding') - ARRAY['qualification_ref', 'release_sha256', 'resolver_ipv4'] = '{}'::jsonb
                AND CASE
                    WHEN p#>>'{live_binding,qualification_ref}' ~ '^[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}$'
                    THEN (p#>>'{live_binding,qualification_ref}')::uuid <> '00000000-0000-0000-0000-000000000000'::uuid
                    ELSE false
                END
                AND p#>>'{live_binding,release_sha256}' ~ '^[0-9a-f]{64}$'
                AND CASE
                    WHEN p#>>'{live_binding,resolver_ipv4}' ~ '^((25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])\.){3}(25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])$'
                    THEN host((p#>>'{live_binding,resolver_ipv4}')::inet) = p#>>'{live_binding,resolver_ipv4}'
                        AND family((p#>>'{live_binding,resolver_ipv4}')::inet) = 4
                        AND NOT ((p#>>'{live_binding,resolver_ipv4}')::inet <<= ANY(ARRAY[
                            '0.0.0.0/8'::inet, '10.0.0.0/8'::inet, '100.64.0.0/10'::inet,
                            '127.0.0.0/8'::inet, '169.254.0.0/16'::inet, '172.16.0.0/12'::inet,
                            '192.0.0.0/24'::inet, '192.0.2.0/24'::inet, '192.31.196.0/24'::inet,
                            '192.52.193.0/24'::inet, '192.88.99.0/24'::inet, '192.168.0.0/16'::inet,
                            '192.175.48.0/24'::inet, '198.18.0.0/15'::inet, '198.51.100.0/24'::inet,
                            '203.0.113.0/24'::inet, '224.0.0.0/3'::inet
                        ]))
                    ELSE false
                END)
        )
        AND NOT EXISTS (
            SELECT 1 FROM (VALUES
                ('output_tokens_per_call', 8192), ('decision_wall_time_ms', 249000),
                ('per_call_wall_time_ms', 122000), ('soft_completion_ms', 120000),
                ('shared_wall_time_ms', 244000), ('phase_wall_time_ms', 254000),
                ('cancel_grace_ms', 2000), ('accounting_window_ms', 3000)
            ) b(k, v)
            WHERE jsonb_typeof(p->'operation_limits'->b.k) IS DISTINCT FROM 'number'
               OR p->'operation_limits'->>b.k IS DISTINCT FROM b.v::text
        )
    WHEN p->>'version' = 'm1_inference_permission_v4' THEN
        (p->>'profile', p->>'recipient') IN (
            ('deepseek-responses-reasoning-v1', 'https://api.deepseek.com/responses'),
            ('deepseek-responses-low-v1', 'https://api.deepseek.com/responses'),
            ('fixture-responses-v1', 'urn:duskweave:fixture:responses:v1'),
            ('fixture-chat-completions-v1', 'urn:duskweave:fixture:chat-completions:v1')
        )
        AND (p->>'run_profile', p->>'execution_mode') = ('autonomous-dns-fixture-v2', 'controlled_fixture')
        AND p->'field_classes' ?& ARRAY['admitted_campaign_decision_feedback', 'admitted_repair_fields_codes']
        AND NOT EXISTS (
            SELECT 1 FROM (VALUES
                ('decision_wall_time_ms', 129000), ('per_call_wall_time_ms', 62000),
                ('soft_completion_ms', 60000), ('shared_wall_time_ms', 124000),
                ('phase_wall_time_ms', 134000), ('cancel_grace_ms', 2000), ('accounting_window_ms', 3000)
            ) b(k, v)
            WHERE jsonb_typeof(p->'operation_limits'->b.k) IS DISTINCT FROM 'number'
               OR p->'operation_limits'->>b.k IS DISTINCT FROM b.v::text
        )
    WHEN p->>'version' = 'm1_inference_permission_v3' THEN
        (p->>'run_profile', p->>'execution_mode', p->>'profile', p->>'recipient') IN (
            ('autonomous-dns-fixture-v1', 'controlled_fixture', 'deterministic-autonomous-v1', 'urn:duskweave:fixture:inference:v1'),
            ('autonomous-dns-provider-fixture-v1', 'controlled_fixture', 'deepseek-responses-autonomous-v1', 'https://api.deepseek.com/responses'),
            ('autonomous-dns-v1', 'live', 'deepseek-responses-autonomous-v1', 'https://api.deepseek.com/responses')
        )
        AND p->'field_classes' ?& ARRAY['admitted_campaign_decision_feedback', 'admitted_repair_fields_codes']
        AND NOT EXISTS (
            SELECT 1 FROM (VALUES
                ('decision_wall_time_ms', 45000), ('per_call_wall_time_ms', 20000),
                ('shared_wall_time_ms', 40000), ('phase_wall_time_ms', 50000),
                ('cancel_grace_ms', 2000), ('accounting_window_ms', 3000)
            ) b(k, v)
            WHERE p->'operation_limits'->b.k IS DISTINCT FROM to_jsonb(b.v)
        )
    ELSE (p->>'version', p->>'profile') IN (('m1_inference_permission_v1', 'deepseek-responses-v1'), ('m1_inference_permission_v2', 'deepseek-responses-envelope32-v1'))
        AND p->>'recipient' = 'https://api.deepseek.com/responses'
        AND NOT p ?| ARRAY['run_profile', 'execution_mode']
    END, false)
$$;

REVOKE ALL ON FUNCTION execution.inference_profile_matches(jsonb) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION execution.inference_profile_matches(jsonb) TO dw_m1_broker;

-- 3. execution.run_start(jsonb, text) from actual 0039 + closed public HTTPS branch.
CREATE OR REPLACE FUNCTION execution.run_start(q jsonb, release text) RETURNS boolean
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_variable
DECLARE
    x execution.autonomous_runs; r uuid; e uuid; c uuid; n bigint;
    s jsonb; p jsonb; deadline bigint; pro_v2 boolean;
    hl boolean; hl_lab boolean; hl_public boolean; hl_live boolean; is_live boolean; exp_purpose text;
BEGIN
    IF NOT pg_has_role(session_user, 'dw_m1_broker', 'MEMBER') OR release !~ '^[0-9a-f]{64}$'
       OR jsonb_typeof(q) IS DISTINCT FROM 'object' OR octet_length(q::text) > 16384
       OR q - ARRAY['version','run_id','run_profile','execution_mode','deadline_at_ms','context','seed_names','inference_profile','live_binding'] <> '{}'::jsonb
       OR NOT coalesce((q->>'version', q->>'run_profile') IN (
           ('m1_autonomous_run_request_v1','autonomous-dns-fixture-v1'),
           ('m1_autonomous_run_request_v1','autonomous-dns-provider-fixture-v1'),
           ('m1_autonomous_run_request_v2','autonomous-dns-fixture-v2'),
           ('m1_autonomous_run_request_v3','autonomous-dns-fixture-v2'),
           ('m1_autonomous_run_request_v4','autonomous-dns-genai-live-v1'),
           ('m1_autonomous_run_request_v4','autonomous-dns-genai-lab-v1'),
           ('m1_https_loop_v1','m1_https_loop_v1'),
           ('m1_https_loop_v1','autonomous-https-genai-lab-v1'),
           ('m1_https_loop_v1','autonomous-https-genai-live-v1')
       ), false)
       OR (q->>'version' = 'm1_autonomous_run_request_v1' AND q ? 'inference_profile')
       OR (q->>'version' IN ('m1_autonomous_run_request_v2','m1_autonomous_run_request_v3','m1_autonomous_run_request_v4','m1_https_loop_v1') AND jsonb_typeof(q->'inference_profile') IS DISTINCT FROM 'string') THEN
        RAISE EXCEPTION 'run_request_refused';
    END IF;
    hl := q->>'version' = 'm1_https_loop_v1';
    hl_lab := hl AND q->>'run_profile' = 'autonomous-https-genai-lab-v1';
    hl_public := hl AND q->>'run_profile' = 'autonomous-https-genai-live-v1';
    hl_live := hl_lab OR hl_public;
    is_live := q->>'version' = 'm1_autonomous_run_request_v4' OR hl_live;
    IF (NOT is_live AND q ? 'live_binding')
       OR (is_live AND (jsonb_typeof(q->'live_binding') IS DISTINCT FROM 'object'
           OR NOT q->'live_binding' ?& ARRAY['qualification_ref','release_sha256','resolver_ipv4']
           OR (q->'live_binding') - ARRAY['qualification_ref','release_sha256','resolver_ipv4'] <> '{}'::jsonb))
       OR q->>'execution_mode' IS DISTINCT FROM (CASE WHEN is_live THEN 'live' ELSE 'controlled_fixture' END)
       OR jsonb_typeof(q->'seed_names') IS DISTINCT FROM 'array' OR jsonb_array_length(q->'seed_names') NOT BETWEEN 1 AND 8
       OR jsonb_array_length(q#>'{context,candidates}') <> jsonb_array_length(q->'seed_names')
       OR (hl AND NOT (
           (NOT hl_live AND q->>'inference_profile' IN ('fixture-genai-v4-pro-low-v2', 'deepseek-genai-v4-pro-low-v2'))
           OR (hl_lab AND q->>'inference_profile' = 'fixture-genai-v4-pro-low-v2')
           OR (hl_public AND q->>'inference_profile' = 'deepseek-genai-v4-pro-low-v2')
       )) THEN
        RAISE EXCEPTION 'run_request_refused';
    END IF;
    IF q->>'version' IN ('m1_autonomous_run_request_v2','m1_autonomous_run_request_v3','m1_autonomous_run_request_v4','m1_https_loop_v1') AND (
        jsonb_typeof(q->'context') IS DISTINCT FROM 'object'
        OR (q->'context') - ARRAY['version','mission','candidates'] <> '{}'::jsonb
        OR q#>>'{context,version}' IS DISTINCT FROM 'm1_context_prepare_request_v1'
        OR jsonb_typeof(q#>'{context,candidates}') IS DISTINCT FROM 'array'
        OR EXISTS (SELECT 1 FROM jsonb_array_elements(q#>'{context,candidates}') v WHERE
            jsonb_typeof(v) IS DISTINCT FROM 'object' OR v - ARRAY['asset_ref','priority'] <> '{}'::jsonb
            OR jsonb_typeof(v->'asset_ref') IS DISTINCT FROM 'string' OR coalesce(v->>'priority','') NOT IN ('high','medium','low'))
    ) THEN
        RAISE EXCEPTION 'run_request_refused';
    END IF;
    IF q->>'version' = 'm1_autonomous_run_request_v4' AND (
        jsonb_array_length(q->'seed_names') <> 1 OR jsonb_array_length(q#>'{context,candidates}') <> 1
        OR (q->>'run_profile' = 'autonomous-dns-genai-lab-v1' AND (q#>>'{seed_names,0,name}' IS NULL OR q#>>'{seed_names,0,name}' !~ '^.+\.duskweave\.test$'))
    ) THEN
        RAISE EXCEPTION 'run_request_refused';
    END IF;
    IF hl_lab AND (
        jsonb_array_length(q->'seed_names') <> 1 OR jsonb_array_length(q#>'{context,candidates}') <> 1
        OR q#>>'{seed_names,0,name}' IS DISTINCT FROM 'head.duskweave.test'
        OR q#>>'{live_binding,resolver_ipv4}' IS DISTINCT FROM '192.0.2.53'
    ) THEN
        RAISE EXCEPTION 'run_request_refused';
    END IF;
    IF hl_public AND (
        jsonb_array_length(q->'seed_names') <> 1 OR jsonb_array_length(q#>'{context,candidates}') <> 1
        OR jsonb_typeof(q #> '{seed_names,0,name}') IS DISTINCT FROM 'string'
        OR q#>>'{seed_names,0,name}' IS NULL
        OR octet_length(q#>>'{seed_names,0,name}') > 253
        OR q#>>'{seed_names,0,name}' !~ '^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?(\.[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?)+$'
        OR q#>>'{seed_names,0,name}' ~ '(^|\.)xn--'
        OR q#>>'{seed_names,0,name}' ~ '^[0-9]+\.[0-9]+\.[0-9]+\.[0-9]+$'
        OR q#>>'{live_binding,resolver_ipv4}' IS NULL
        OR q#>>'{live_binding,resolver_ipv4}' !~ '^((25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])\.){3}(25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])$'
        OR (q#>>'{live_binding,resolver_ipv4}')::inet <<= ANY(ARRAY[
            '0.0.0.0/8'::inet, '10.0.0.0/8'::inet, '100.64.0.0/10'::inet,
            '127.0.0.0/8'::inet, '169.254.0.0/16'::inet, '172.16.0.0/12'::inet,
            '192.0.0.0/24'::inet, '192.0.2.0/24'::inet, '192.31.196.0/24'::inet,
            '192.52.193.0/24'::inet, '192.88.99.0/24'::inet, '192.168.0.0/16'::inet,
            '192.175.48.0/24'::inet, '198.18.0.0/15'::inet, '198.51.100.0/24'::inet,
            '203.0.113.0/24'::inet, '224.0.0.0/3'::inet
        ])
    ) THEN
        RAISE EXCEPTION 'run_request_refused';
    END IF;
    r := (q->>'run_id')::uuid; e := (q#>>'{context,mission,engagement_id}')::uuid; c := (q#>>'{context,mission,campaign_id}')::uuid;
    IF '00000000-0000-0000-0000-000000000000'::uuid IN (r, e, c) THEN RAISE EXCEPTION 'run_request_refused'; END IF;
    PERFORM pg_advisory_xact_lock(hashtextextended(e::text || ':' || c::text, 0));
    SELECT * INTO x FROM execution.autonomous_runs WHERE run_id = r;
    IF FOUND THEN
        IF x.request IS DISTINCT FROM q OR x.release_sha256 <> release
           OR x.writer_oid <> (SELECT oid FROM pg_catalog.pg_roles WHERE rolname = session_user) THEN
            RAISE EXCEPTION 'run_identity_conflict';
        END IF;
        RETURN false;
    END IF;
    IF hl THEN
        IF EXISTS (
            SELECT 1 FROM execution.autonomous_runs ar
            WHERE (ar.e, ar.c) = (e, c)
              AND (ar.request->>'version' IS DISTINCT FROM 'm1_https_loop_v1'
                   OR ar.request->>'run_profile' IS DISTINCT FROM (q->>'run_profile')
                   OR ar.request->>'execution_mode' IS DISTINCT FROM (q->>'execution_mode'))
        ) OR EXISTS (
            SELECT 1 FROM execution.autonomous_runs ar
            LEFT JOIN execution.autonomous_control ac USING (run_id)
            WHERE (ar.e, ar.c) = (e, c)
              AND coalesce(ac.status, 'running') IN ('running', 'unknown', 'unknown_supervisor_lost')
        ) OR (hl_live AND EXISTS (
            SELECT 1 FROM execution.live_effect_sessions a
            JOIN execution.live_effect_control b ON b.attempt = a.attempt
            WHERE (a.e, a.c) = (e, c)
              AND (b.phase <> 'closed' OR (b.possibly_started AND NOT EXISTS (
                  SELECT 1 FROM execution.live_effect_events z WHERE z.attempt = a.attempt AND z.phase = 'result_recorded'
              )))
        )) THEN
            RAISE EXCEPTION 'run_identity_conflict';
        END IF;
    ELSIF EXISTS (SELECT 1 FROM execution.autonomous_runs ar WHERE (ar.e, ar.c) = (e, c)) THEN
        RAISE EXCEPTION 'run_identity_conflict';
    END IF;
    pro_v2 := q->>'version' IN ('m1_autonomous_run_request_v3','m1_autonomous_run_request_v4','m1_https_loop_v1')
        AND q->>'inference_profile' IN ('deepseek-genai-v4-pro-low-v2','fixture-genai-v4-pro-low-v2');
    n := floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint; deadline := (q->>'deadline_at_ms')::bigint;
    IF jsonb_typeof(q->'deadline_at_ms') IS DISTINCT FROM 'number' OR q->>'deadline_at_ms' !~ '^[1-9][0-9]*$'
       OR deadline <= n OR deadline > n + (CASE WHEN pro_v2 THEN 640000 WHEN q->>'version' IN ('m1_autonomous_run_request_v2','m1_autonomous_run_request_v3','m1_autonomous_run_request_v4','m1_https_loop_v1') THEN 400000 ELSE 150000 END) THEN
        RAISE EXCEPTION 'run_deadline_refused';
    END IF;
    exp_purpose := CASE q->>'run_profile'
        WHEN 'autonomous-dns-genai-live-v1' THEN 'LIVE'
        WHEN 'autonomous-https-genai-live-v1' THEN 'LIVE'
        WHEN 'autonomous-https-genai-lab-v1' THEN 'HTTPS_LOOP_LAB'
        ELSE 'LAB' END;
    s := mission.current_inference_publication(e, c, r); p := s->'fields'->'m1_inference_permission';
    IF s IS NULL OR NOT execution.inference_profile_matches(p)
       OR (p->>'version', p->>'run_profile', p->>'execution_mode') IS DISTINCT FROM (
           CASE WHEN hl THEN 'm1_https_loop_v1' WHEN q->>'version' = 'm1_autonomous_run_request_v4' THEN 'm1_inference_permission_v6' WHEN q->>'version' = 'm1_autonomous_run_request_v3' THEN 'm1_inference_permission_v5' WHEN q->>'version' = 'm1_autonomous_run_request_v2' THEN 'm1_inference_permission_v4' ELSE 'm1_inference_permission_v3' END,
           q->>'run_profile', q->>'execution_mode')
       OR (q->>'version' IN ('m1_autonomous_run_request_v2','m1_autonomous_run_request_v3','m1_autonomous_run_request_v4','m1_https_loop_v1') AND q->>'inference_profile' IS DISTINCT FROM p->>'profile')
       OR (hl_public AND s#>>'{fields,m1_permission,resolver_ipv4}' IS DISTINCT FROM q#>>'{live_binding,resolver_ipv4}')
       OR (is_live AND (q->'live_binding' IS DISTINCT FROM p->'live_binding' OR q#>>'{live_binding,release_sha256}' IS DISTINCT FROM release
           OR NOT EXISTS (SELECT 1 FROM execution.live_qualifications z WHERE z.qualification_ref = (q#>>'{live_binding,qualification_ref}')::uuid
               AND z.run_profile = q->>'run_profile' AND z.release_sha256 = release AND host(z.resolver_ipv4) = q#>>'{live_binding,resolver_ipv4}'
               AND n >= z.valid_from_ms AND n < z.valid_until_ms AND z.purpose = exp_purpose)))
       OR q#>'{context,mission}' IS DISTINCT FROM jsonb_build_object('version','m1_inference_reservation_request_v1','engagement_id',e,'campaign_id',c,'operator_ref',s->'fields'->'operator_ref','expected_mission_revision',1,'permission_id',p->'permission_id','goal_ref',s->'fields'->'goal_ref','exercise_mode',s->'fields'->'exercise_mode')
       OR NOT p->'field_classes' ?& ARRAY['mission_question_constraints','scoped_opaque_references','owner_qualified_summaries','admitted_operator_premises','manifest_availability','omissions_unknown','capacity','admitted_repair_fields_codes','admitted_campaign_decision_feedback']
       OR EXISTS (SELECT 1 FROM jsonb_array_elements(q->'seed_names') WITH ORDINALITY a(v, i)
           WHERE v - ARRAY['asset_ref','name'] <> '{}'::jsonb OR v->'asset_ref' IS DISTINCT FROM q#>'{context,candidates}'->(i::int - 1)->'asset_ref'
              OR NOT s->'fields'->'included_assets' @> jsonb_build_array(v->'asset_ref') OR s->'fields'->'excluded_assets' @> jsonb_build_array(v->'asset_ref'))
       OR EXISTS (SELECT 1 FROM (VALUES
           ('calls', CASE WHEN hl THEN 2 ELSE 4 END),
           ('request_bytes', CASE WHEN hl THEN 32768 ELSE 65536 END),
           ('response_bytes', CASE WHEN hl THEN 131072 ELSE 262144 END),
           ('output_token_capacity', CASE WHEN hl THEN 16384 WHEN pro_v2 THEN 32768 ELSE 16384 END),
           ('wall_time_ms', CASE WHEN hl THEN 249000 WHEN pro_v2 THEN 498000 WHEN q->>'version' IN ('m1_autonomous_run_request_v2','m1_autonomous_run_request_v3','m1_autonomous_run_request_v4') THEN 258000 ELSE 90000 END)
       ) b(k, v) WHERE NOT coalesce((p->'campaign_limits'->>b.k)::numeric >= (execution.inference_capacity_snapshot(e, c)->'charged'->>b.k)::numeric + b.v, false)) THEN
        RAISE EXCEPTION 'run_authority_unavailable';
    END IF;
    deadline := least(deadline, (s->'fields'->>'ends_at')::bigint * 1000, (p->>'ends_at')::bigint * 1000);
    INSERT INTO execution.autonomous_runs VALUES (
        r, e, c, (SELECT oid FROM pg_catalog.pg_roles WHERE rolname = session_user), q,
        gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), gen_random_uuid(), gen_random_uuid(),
        release, CASE WHEN is_live THEN (q#>>'{live_binding,qualification_ref}')::uuid ELSE gen_random_uuid() END, deadline
    ) RETURNING * INTO x;
    INSERT INTO execution.autonomous_control VALUES (r, least(n + 2000, deadline), 'running', NULL, false);
    IF hl THEN
        INSERT INTO execution.https_loop_steps (run_id, e, c, step_index, decision_id, next_decision_id, decision_phase, acquisition_phase, status, protection_state, updated_at_ms)
        VALUES (r, e, c, 1, x.decision_one, NULL, 'decision_one', 'acquisition_one', 'pending', 'none', n);
    END IF;
    PERFORM execution.run_current(r);
    RETURN true;
END $$;

REVOKE ALL ON FUNCTION execution.run_start(jsonb, text) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION execution.run_start(jsonb, text) TO dw_m1_broker;

-- 4. execution.inference_window_ms(uuid, uuid, uuid) from actual 0038 + public LIVE purpose.
CREATE OR REPLACE FUNCTION execution.inference_window_ms(e uuid, c uuid, d uuid) RETURNS bigint
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_variable
DECLARE
    s jsonb; p jsonb; n bigint; l jsonb; run uuid; phase text;
    started bigint; phase_end bigint; decision_end bigint;
    w execution.inference_decision_windows; ar execution.autonomous_runs;
    lq execution.live_qualifications; pro_v2 boolean; is_live_qual boolean; exp_purpose text;
BEGIN
    s := mission.current_inference_publication(e, c, d);
    p := s->'fields'->'m1_inference_permission';
    l := p->'operation_limits';
    IF EXISTS (
        SELECT 1 FROM execution.inference_closures z LEFT JOIN cognition.reasoning_decisions q
            ON (q.e, q.c, q.d) = (z.e, z.c, z.d)
        WHERE (z.e, z.c) = (e, c) AND (
            q.event IS NULL OR NOT EXISTS (
                SELECT 1 FROM trajectory.reasoning_history h
                WHERE (h.engagement_id, h.campaign_id, h.operation_id, h.event_id, h.status, h.contract) = (z.e, z.c, z.d, q.event, 'accepted', q.payload)
            ) OR EXISTS (
                SELECT 1 FROM trajectory.reasoning_history h
                WHERE (h.engagement_id, h.campaign_id) = (z.e, z.c)
                  AND (h.operation_id = z.d OR h.event_id = q.event) AND h.status = 'anomaly'
            )
        )
    ) THEN
        RAISE EXCEPTION 'inference_prior_history_unqualified';
    END IF;
    IF p->>'version' IN ('m1_inference_permission_v3', 'm1_inference_permission_v4', 'm1_inference_permission_v5', 'm1_inference_permission_v6', 'm1_https_loop_v1') THEN
        ar := execution.find_decision_run(e, c, d);
        run := ar.run_id;
        IF ar.request->>'version' = 'm1_https_loop_v1' THEN
            SELECT st.decision_phase INTO phase FROM execution.https_loop_steps st
            WHERE st.run_id = run AND st.decision_id = d;
        ELSE
            phase := CASE WHEN ar.decision_one = d THEN 'decision_one' ELSE 'decision_two' END;
        END IF;
        PERFORM execution.run_current(run);
        IF NOT EXISTS (SELECT 1 FROM execution.autonomous_control y WHERE y.run_id = run AND y.phase = phase AND y.claimed) THEN
            RAISE EXCEPTION 'run_phase_refused';
        END IF;
    END IF;
    pro_v2 := coalesce(p->>'version' IN ('m1_inference_permission_v5', 'm1_inference_permission_v6', 'm1_https_loop_v1')
        AND p->>'profile' IN ('deepseek-genai-v4-pro-low-v2', 'fixture-genai-v4-pro-low-v2'), false);
    n := floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint;
    IF s IS NULL OR NOT execution.inference_profile_matches(p) OR p->>'version' = 'm1_inference_permission_v1'
       OR p->'provider_terms_approved' IS DISTINCT FROM 'true'::jsonb
       OR NOT coalesce(p->'field_classes' ? 'admitted_repair_fields_codes', false)
       OR n < (s->'fields'->>'starts_at')::bigint * 1000 OR n < (p->>'starts_at')::bigint * 1000
       OR EXISTS (
           SELECT 1 FROM (VALUES
               ('json_depth', 32), ('collection_entries', 64), ('response_bytes', 65536),
               ('proposal_bytes', 8192), ('text_field_bytes', 1024), ('repair_bytes', 2048),
               ('repair_error_codes', 8), ('connect_time_ms', 5000), ('calls_per_decision', 2),
               ('output_tokens_per_call', CASE WHEN pro_v2 THEN 8192 ELSE 4096 END), ('concurrency', 1)
           ) b(k, v)
           WHERE l->b.k IS DISTINCT FROM to_jsonb(b.v)
       ) THEN
        RAISE EXCEPTION 'inference_authority_unavailable';
    END IF;
    is_live_qual := p->>'version' = 'm1_inference_permission_v6'
        OR (p->>'version' = 'm1_https_loop_v1' AND ar.request->>'execution_mode' = 'live');
    IF is_live_qual THEN
        exp_purpose := CASE ar.request->>'run_profile'
            WHEN 'autonomous-dns-genai-live-v1' THEN 'LIVE'
            WHEN 'autonomous-https-genai-live-v1' THEN 'LIVE'
            WHEN 'autonomous-https-genai-lab-v1' THEN 'HTTPS_LOOP_LAB'
            ELSE 'LAB' END;
        SELECT * INTO lq FROM execution.live_qualifications z WHERE z.qualification_ref = ar.qualification_ref;
        IF NOT FOUND OR n < lq.valid_from_ms OR n >= lq.valid_until_ms
           OR ar.qualification_ref IS DISTINCT FROM (ar.request#>>'{live_binding,qualification_ref}')::uuid
           OR ar.request#>>'{live_binding,release_sha256}' IS DISTINCT FROM ar.release_sha256
           OR lq.run_profile IS DISTINCT FROM (ar.request->>'run_profile')
           OR lq.purpose IS DISTINCT FROM exp_purpose
           OR lq.release_sha256 IS DISTINCT FROM ar.release_sha256
           OR host(lq.resolver_ipv4) IS DISTINCT FROM (ar.request#>>'{live_binding,resolver_ipv4}') THEN
            RAISE EXCEPTION 'live_qualification_unavailable';
        END IF;
    END IF;
    IF p->>'version' IN ('m1_inference_permission_v4', 'm1_inference_permission_v5', 'm1_inference_permission_v6', 'm1_https_loop_v1') THEN
        SELECT * INTO w FROM execution.inference_decision_windows a WHERE (a.e, a.c, a.d) = (e, c, d);
        IF NOT FOUND THEN
            SELECT recorded_at_ms INTO started FROM execution.autonomous_phases WHERE run_id = run AND autonomous_phases.phase = phase AND status = 'started';
            IF started IS NULL OR n >= started + 5000 THEN RAISE EXCEPTION 'inference_preparation_expired'; END IF;
            SELECT least(started + CASE WHEN pro_v2 THEN 254000 ELSE 134000 END, x.deadline_at_ms, (p->>'ends_at')::bigint * 1000, (s#>>'{fields,ends_at}')::bigint * 1000, lq.valid_until_ms)
                INTO phase_end FROM execution.autonomous_runs x WHERE x.run_id = run;
            decision_end := least(n + CASE WHEN pro_v2 THEN 249000 ELSE 129000 END, phase_end, lq.valid_until_ms);
            INSERT INTO execution.inference_decision_windows
            VALUES (e, c, d, (SELECT oid FROM pg_catalog.pg_roles WHERE rolname = session_user),
                n, least(n + CASE WHEN pro_v2 THEN 244000 ELSE 124000 END, decision_end - 5000, lq.valid_until_ms), decision_end, phase_end)
            ON CONFLICT DO NOTHING;
            SELECT * INTO w FROM execution.inference_decision_windows a WHERE (a.e, a.c, a.d) = (e, c, d);
        END IF;
        n := floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint;
        IF w.writer_oid IS DISTINCT FROM (SELECT oid FROM pg_catalog.pg_roles WHERE rolname = session_user) OR n >= w.active_until_ms THEN
            RAISE EXCEPTION 'inference_deadline';
        END IF;
        RETURN least(w.active_until_ms - n, (s#>>'{fields,ends_at}')::bigint * 1000 - n, (p->>'ends_at')::bigint * 1000 - n, lq.valid_until_ms - n);
    END IF;
    RETURN least(CASE WHEN p->>'version' IN ('m1_inference_permission_v3', 'm1_inference_permission_v4', 'm1_inference_permission_v5', 'm1_inference_permission_v6', 'm1_https_loop_v1') THEN CASE WHEN pro_v2 THEN 244000 WHEN p->>'version' IN ('m1_inference_permission_v4', 'm1_inference_permission_v5', 'm1_inference_permission_v6', 'm1_https_loop_v1') THEN 124000 ELSE 40000 END ELSE 20000 END, (l->>'decision_wall_time_ms')::bigint, (s->'fields'->>'ends_at')::bigint * 1000 - n, (p->>'ends_at')::bigint * 1000 - n);
END $$;

REVOKE ALL ON FUNCTION execution.inference_window_ms(uuid, uuid, uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION execution.inference_window_ms(uuid, uuid, uuid) TO dw_m1_broker;

-- 5. execution.genai_binding_valid from actual 0038 + public LIVE purpose.
CREATE OR REPLACE FUNCTION execution.genai_binding_valid(e uuid, c uuid, d uuid, k uuid, p text, i text, b text, h text) RETURNS boolean
LANGUAGE plpgsql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_variable
DECLARE r execution.inference_reservations; ar execution.autonomous_runs; request jsonb; permission jsonb; expected jsonb; p_json jsonb;
BEGIN
    SELECT * INTO r FROM execution.inference_reservations a WHERE (a.engagement_id, a.campaign_id, a.operation_id) = (e, c, d) AND a.record_revision = 1;
    ar := execution.find_decision_run(e, c, d);
    SELECT x.request, m.contract#>'{fields,m1_inference_permission}' INTO request, permission
    FROM execution.autonomous_runs x JOIN mission.registration_outbox m ON (m.engagement_id, m.campaign_id) = (x.e, x.c)
    WHERE x.run_id = ar.run_id;
    p_json := p::jsonb;
    IF r.operation_id IS NULL OR request->>'version' NOT IN ('m1_autonomous_run_request_v3', 'm1_autonomous_run_request_v4', 'm1_https_loop_v1')
       OR permission->>'version' IS DISTINCT FROM (CASE request->>'version' WHEN 'm1_https_loop_v1' THEN 'm1_https_loop_v1' WHEN 'm1_autonomous_run_request_v4' THEN 'm1_inference_permission_v6' ELSE 'm1_inference_permission_v5' END)
       OR NOT execution.inference_profile_matches(permission)
       OR request->>'inference_profile' IS DISTINCT FROM permission->>'profile'
       OR p_json->>'inference_profile' IS DISTINCT FROM permission->>'profile'
       OR (request->>'version' = 'm1_autonomous_run_request_v3' AND (request->>'run_profile' IS DISTINCT FROM 'autonomous-dns-fixture-v2' OR request->>'execution_mode' IS DISTINCT FROM 'controlled_fixture'))
       OR (request->>'version' = 'm1_https_loop_v1' AND (
           (request->>'execution_mode' = 'controlled_fixture' AND (
               request->>'run_profile' IS DISTINCT FROM 'm1_https_loop_v1'
               OR (request ? 'live_binding') OR (permission ? 'live_binding') OR (p_json ?| ARRAY['live_binding', 'qualification_purpose'])
           )) OR (request->>'execution_mode' = 'live' AND (
               request->>'run_profile' NOT IN ('autonomous-https-genai-lab-v1', 'autonomous-https-genai-live-v1')
               OR request->'live_binding' IS DISTINCT FROM permission->'live_binding'
               OR p_json->'live_binding' IS DISTINCT FROM permission->'live_binding'
               OR p_json->>'qualification_purpose' IS DISTINCT FROM CASE request->>'run_profile'
                   WHEN 'autonomous-https-genai-live-v1' THEN 'LIVE'
                   ELSE 'HTTPS_LOOP_LAB' END
           )) OR request->>'execution_mode' NOT IN ('controlled_fixture', 'live')
       ))
       OR (request->>'version' = 'm1_autonomous_run_request_v4' AND (
           request->>'run_profile' NOT IN ('autonomous-dns-genai-live-v1', 'autonomous-dns-genai-lab-v1')
           OR request->>'execution_mode' IS DISTINCT FROM 'live'
           OR request->'live_binding' IS DISTINCT FROM permission->'live_binding'
           OR p_json->'live_binding' IS DISTINCT FROM permission->'live_binding'
           OR p_json->>'qualification_purpose' IS DISTINCT FROM CASE request->>'run_profile' WHEN 'autonomous-dns-genai-live-v1' THEN 'LIVE' ELSE 'LAB' END
       ))
       OR p_json->>'run_profile' IS DISTINCT FROM request->>'run_profile'
       OR p_json->>'execution_mode' IS DISTINCT FROM request->>'execution_mode'
       OR p_json->'permission_id' IS DISTINCT FROM permission->'permission_id'
       OR octet_length(p) > 8192 OR octet_length(i) > 16384 OR b <> '' THEN
        RETURN false;
    END IF;
    IF request->>'version' = 'm1_https_loop_v1' AND NOT EXISTS (
        SELECT 1 FROM execution.native_input_bindings nb
        WHERE (nb.e, nb.c, nb.d) = (e, c, d)
          AND nb.writer_oid = r.writer_oid AND nb.request_id = ar.run_id
          AND nb.pack_digest = encode(sha256(convert_to(p, 'UTF8')), 'hex')
          AND nb.private_endpoint_map IS NOT NULL AND nb.map_version = 'm1_https_endpoint_map_v1'
          AND nb.semantic_template IS NOT NULL AND nb.template_digest ~ '^[0-9a-f]{64}$'
    ) THEN
        RETURN false;
    END IF;
    expected := execution.genai_expected_intent(p_json, r, k, i::jsonb->'repair_error_codes');
    RETURN coalesce(i = execution.genai_canonical(expected) AND h = execution.genai_binding_digest(p, i), false);
EXCEPTION WHEN OTHERS THEN
    RETURN false;
END $$;

REVOKE ALL ON FUNCTION execution.genai_binding_valid(uuid, uuid, uuid, uuid, text, text, text, text) FROM PUBLIC;

-- 6. execution.assert_successor_pack(jsonb, jsonb, jsonb) from actual 0038 + public LIVE purpose.
CREATE OR REPLACE FUNCTION execution.assert_successor_pack(p jsonb, reg jsonb, request jsonb) RETURNS void
LANGUAGE plpgsql IMMUTABLE SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    ref jsonb; candidate jsonb; original jsonb; expected jsonb; ordinal integer;
    https_loop boolean := request->>'version' = 'm1_https_loop_v1';
    is_live boolean := request->>'version' = 'm1_autonomous_run_request_v4'
        OR (request->>'version' = 'm1_https_loop_v1' AND request->>'execution_mode' = 'live');
    exp_purpose text := CASE
        WHEN request->>'run_profile' IN ('autonomous-dns-genai-live-v1', 'autonomous-https-genai-live-v1') THEN 'LIVE'
        WHEN request->>'run_profile' = 'autonomous-https-genai-lab-v1' THEN 'HTTPS_LOOP_LAB'
        ELSE 'LAB' END;
    exp_https_source text := CASE WHEN request->>'execution_mode' = 'live' THEN 'issued_https_acquisition' ELSE 'fixture_https_acquisition' END;
    keys text[] := ARRAY['version','engagement_id','campaign_id','decision_id','permission_id','mission_revision','goal_ref',
        'exercise_mode','scope','question','evaluated_at','owner_views','references','candidates','omissions','pending_unknown',
        'manifests','remaining_capacity','execution_mode','run_profile','inference_profile','predecessor']
        || CASE WHEN is_live THEN ARRAY['live_binding','qualification_purpose'] ELSE '{}'::text[] END;
    cand_keys text[] := CASE WHEN https_loop
        THEN ARRAY['reference','priority','status','terrain_references','endpoint_references','https_references']
        ELSE ARRAY['reference','priority','status','terrain_references'] END;
BEGIN
    IF NOT is_live AND (p ?| ARRAY['live_binding', 'qualification_purpose']) THEN
        RAISE EXCEPTION 'run_pack_source_refused';
    END IF;
    IF is_live AND (
        p->'live_binding' IS DISTINCT FROM reg#>'{fields,m1_inference_permission,live_binding}'
        OR p->>'qualification_purpose' IS DISTINCT FROM exp_purpose
    ) THEN
        RAISE EXCEPTION 'run_pack_source_refused';
    END IF;
    IF jsonb_typeof(p) IS DISTINCT FROM 'object' OR NOT p ?& keys OR p - keys <> '{}'
       OR p->'permission_id' IS DISTINCT FROM reg#>'{fields,m1_inference_permission,permission_id}'
       OR p->>'mission_revision' IS DISTINCT FROM '1' OR jsonb_typeof(p->'mission_revision') IS DISTINCT FROM 'number'
       OR p->'goal_ref' IS DISTINCT FROM reg#>'{fields,goal_ref}'
       OR p->'exercise_mode' IS DISTINCT FROM reg#>'{fields,exercise_mode}'
       OR p->'scope' IS DISTINCT FROM jsonb_build_object('owner', 'mission', 'publication_ref', reg->'event_id')
       OR (https_loop AND p->>'question' IS DISTINCT FROM 'Select next authorized candidate for dns_udp or single-endpoint https-head-v1 (endpoint_N), or retain/defer/stop/capability_gap. Use issued IDs only; HEAD tests one endpoint and never proves whole-host reachability or objective completion.')
       OR (NOT https_loop AND p->>'question' IS DISTINCT FROM 'Which already-authorized, mission-relevant HTTPS candidate is the best next subject for access-validation planning within the permitted contact envelope, and which routing or response premise still needs observation, a different candidate, or deferral?'
           AND (request->>'version' IS DISTINCT FROM 'm1_autonomous_run_request_v4'
               OR p->>'version' IS DISTINCT FROM 'm1_context_pack_autonomous_v4'
               OR p->>'question' IS DISTINCT FROM 'Which mission-relevant routing uncertainty warrants a bounded DNS observation, or is retain, defer or stop better? An admitted_operator_seed reference identifies a hostname seed held by the Broker; select that asset reference with dns_udp without inventing or disclosing the name. A seed is a premise, not observed DNS and not an execution grant; the Broker rechecks current input binding, scope and permission. Only DNS observation is executable in this run; HTTPS contact is unavailable. Read Terrain availability and omissions together: shown_claims=0 means no eligible claims are displayed, not never queried or not loaded. A view_request records owner_view_requested and ends this run without fetching a view, executing DNS or another decision; it does not refresh an already loaded empty view. With committed predecessor feedback, explain whether evidence supports or revises the hypothesis; further effects remain proposals. DNS is optional.'))
       OR jsonb_typeof(p->'evaluated_at') IS DISTINCT FROM 'number' OR coalesce(p->>'evaluated_at', '') !~ '^[1-9][0-9]*$'
       OR jsonb_typeof(p->'references') IS DISTINCT FROM 'array' OR jsonb_typeof(p->'candidates') IS DISTINCT FROM 'array'
       OR jsonb_typeof(p->'owner_views') IS DISTINCT FROM 'array' THEN
        RAISE EXCEPTION 'run_pack_source_refused';
    END IF;
    IF jsonb_array_length(p->'candidates') NOT BETWEEN 1 AND 8 OR jsonb_array_length(p->'owner_views') <> 6
       OR (SELECT count(DISTINCT v->>'owner') FROM jsonb_array_elements(p->'owner_views') v) <> 6
       OR EXISTS (SELECT 1 FROM jsonb_array_elements(p->'owner_views') v WHERE coalesce(v->>'owner', '') NOT IN
           ('mission', 'cyber_terrain', 'foothold_graph', 'attack_path_view', 'objective_state', 'campaign_trajectory'))
       OR NOT EXISTS (SELECT 1 FROM jsonb_array_elements(p->'owner_views') v WHERE v = jsonb_build_object('owner', 'mission',
           'availability', 'available', 'revision', 1, 'frontier', reg->'event_id', 'evaluated_at', p->'evaluated_at'))
       OR (SELECT count(*) FROM jsonb_array_elements(p->'references') v WHERE v->>'owner' = 'mission') <> 1
       OR (SELECT count(*) FROM jsonb_array_elements(p->'references') v WHERE v->>'owner' = 'operator') <> jsonb_array_length(p->'candidates') THEN
        RAISE EXCEPTION 'run_pack_source_refused';
    END IF;
    FOR ref IN SELECT value FROM jsonb_array_elements(p->'references') LOOP
        CASE ref->>'owner'
            WHEN 'mission' THEN
                expected := jsonb_build_object('id', 'mission', 'owner', 'mission', 'entity', reg->'campaign_id', 'revision', 1,
                    'lineage', jsonb_build_array(reg->'event_id', reg->'operation_id'), 'perceived_at', reg->'occurred_at',
                    'time_uncertainty', 'unspecified_by_owner', 'status', 'owner_published', 'tier', NULL,
                    'freshness', 'as_of_snapshot', 'completeness', 'scope_reference');
                IF ref IS DISTINCT FROM expected THEN RAISE EXCEPTION 'run_pack_source_refused'; END IF;
            WHEN 'operator' THEN
                SELECT value INTO original FROM jsonb_array_elements(request#>'{context,candidates}') WHERE value->'asset_ref' = ref->'entity';
                IF original IS NULL OR NOT (reg#>'{fields,included_assets}') @> jsonb_build_array(ref->'entity')
                   OR (reg#>'{fields,excluded_assets}') @> jsonb_build_array(ref->'entity') THEN
                    RAISE EXCEPTION 'run_pack_source_refused';
                END IF;
                expected := jsonb_build_object('id', ref->'id', 'owner', 'operator', 'entity', original->'asset_ref', 'revision', NULL, 'lineage', '[]'::jsonb,
                    'source', 'admitted_operator_seed', 'perceived_at', NULL, 'time_uncertainty', 'unknown', 'status', 'premise',
                    'tier', NULL, 'freshness', 'unknown', 'completeness', 'declared_only');
                IF ref IS DISTINCT FROM expected THEN RAISE EXCEPTION 'run_pack_source_refused'; END IF;
            WHEN 'cyber_terrain' THEN
                IF NOT EXISTS (SELECT 1 FROM jsonb_array_elements(p->'references') a WHERE a->>'owner' = 'operator' AND a->'entity' = ref->'asset_ref') THEN
                    RAISE EXCEPTION 'run_pack_source_refused';
                END IF;
                IF https_loop AND coalesce(ref->>'id', '') ~ '^endpoint_[0-9]+$' THEN
                    IF NOT ref ?& ARRAY['id','owner','source','entity','asset_ref','parent_revision','port','method','approved_path','valid_until','ttl_seconds','freshness','status']
                       OR ref - ARRAY['id','owner','source','entity','asset_ref','parent_revision','port','method','approved_path','valid_until','ttl_seconds','freshness','status'] <> '{}'
                       OR ref->>'source' IS DISTINCT FROM 'issued_endpoint_binding'
                       OR ref->'port' IS DISTINCT FROM '443'::jsonb OR ref->>'method' IS DISTINCT FROM 'HEAD' THEN
                        RAISE EXCEPTION 'run_pack_source_refused';
                    END IF;
                ELSIF https_loop AND coalesce(ref->>'id', '') ~ '^https_[0-9]+$' THEN
                    IF NOT ref ?& ARRAY['id','owner','source','entity','asset_ref','revision','parent_revision','endpoint_ref','outcome','status_code','redirect','endpoint_reachable','whole_host_proven','objective_completed','perceived_at','evaluated_at','limitations','status']
                       OR ref - ARRAY['id','owner','source','entity','asset_ref','revision','parent_revision','endpoint_ref','outcome','status_code','redirect','endpoint_reachable','whole_host_proven','objective_completed','perceived_at','evaluated_at','limitations','status'] <> '{}'
                       OR ref->>'source' IS DISTINCT FROM exp_https_source
                       OR ref->'whole_host_proven' IS DISTINCT FROM 'false'::jsonb
                       OR ref->'objective_completed' IS DISTINCT FROM 'false'::jsonb THEN
                        RAISE EXCEPTION 'run_pack_source_refused';
                    END IF;
                ELSIF ref - ARRAY['id','owner','source','entity','asset_ref','vantage_ref','revision','lineage','perceived_at','time_uncertainty',
                    'evaluated_at','temporal_frontier','valid_until','ttl_seconds','status','tier','freshness','completeness','limitations','corroborated','conflicted','integrity_hold'] <> '{}' THEN
                    RAISE EXCEPTION 'run_pack_source_refused';
                END IF;
            WHEN 'campaign_trajectory' THEN
                IF p#>>'{predecessor,availability}' IS DISTINCT FROM 'committed' OR ref->>'id' IS DISTINCT FROM 'previous_decision'
                   OR ref - ARRAY['id','owner','source','entity','event','recorded_at','status'] <> '{}' THEN
                    RAISE EXCEPTION 'run_pack_source_refused';
                END IF;
            ELSE
                RAISE EXCEPTION 'run_pack_source_refused';
        END CASE;
    END LOOP;
    FOR candidate, ordinal IN SELECT value, n::integer FROM jsonb_array_elements(p->'candidates') WITH ORDINALITY a(value, n) LOOP
        SELECT value INTO ref FROM jsonb_array_elements(p->'references') WHERE value->>'owner' = 'operator' AND value->'id' = candidate->'reference';
        SELECT value INTO original FROM jsonb_array_elements(request#>'{context,candidates}') WHERE value->'asset_ref' = ref->'entity';
        IF ref IS NULL OR original IS NULL OR candidate->>'reference' IS DISTINCT FROM 'asset_' || (ordinal - 1)::text
           OR candidate->>'status' IS DISTINCT FROM 'operator_premise' OR candidate->'priority' IS DISTINCT FROM original->'priority'
           OR candidate - cand_keys <> '{}' THEN
            RAISE EXCEPTION 'run_pack_source_refused';
        END IF;
    END LOOP;
END $$;

REVOKE ALL ON FUNCTION execution.assert_successor_pack(jsonb, jsonb, jsonb) FROM PUBLIC;

-- 7. execution.assert_autonomous_pack(uuid, uuid, uuid, jsonb, jsonb) from actual 0038 + public LIVE purpose.
CREATE OR REPLACE FUNCTION execution.assert_autonomous_pack(e uuid, c uuid, d uuid, p jsonb, cfg jsonb) RETURNS void
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_variable
DECLARE
    x execution.autonomous_runs; expected jsonb; prior jsonb; seed text; permission jsonb;
    registration jsonb; expected_timing text; step_idx integer; has_eps boolean; expected_manifests jsonb;
BEGIN
    x := execution.find_decision_run(e, c, d);
    IF x.run_id IS NULL THEN RAISE EXCEPTION 'run_pack_binding_refused'; END IF;
    registration := execution.run_current(x.run_id);
    permission := registration#>'{fields,m1_inference_permission}';
    IF x.request->>'version' IN ('m1_autonomous_run_request_v2', 'm1_autonomous_run_request_v3', 'm1_autonomous_run_request_v4', 'm1_https_loop_v1') THEN
        PERFORM execution.assert_successor_pack(p, registration, x.request);
        IF (p->>'evaluated_at')::bigint > floor(extract(epoch FROM clock_timestamp()))::bigint
           OR (p->>'evaluated_at')::bigint < (registration->>'occurred_at')::bigint THEN
            RAISE EXCEPTION 'run_pack_source_refused';
        END IF;
    END IF;
    expected_timing := CASE WHEN x.request->>'version' IN ('m1_autonomous_run_request_v3', 'm1_autonomous_run_request_v4', 'm1_https_loop_v1')
        AND x.request->>'inference_profile' IN ('deepseek-genai-v4-pro-low-v2', 'fixture-genai-v4-pro-low-v2')
        THEN 'reasoning-bounded-pro-v2' ELSE 'reasoning-bounded-v1' END;
    IF x.request->>'version' = 'm1_https_loop_v1' THEN
        has_eps := EXISTS (
            SELECT 1 FROM jsonb_array_elements(p->'references') ref
            WHERE ref->>'owner' = 'cyber_terrain' AND coalesce(ref->>'id', '') ~ '^endpoint_[0-9]+$'
        );
        IF x.request->>'execution_mode' = 'live' THEN
            expected_manifests := jsonb_build_array(
                jsonb_build_object('availability', 'qualified', 'execution_mode', 'live', 'profile', 'dns-routing-v2',
                    'qualification_ref', x.qualification_ref, 'reference', 'dns_udp', 'release_sha256', x.release_sha256,
                    'schema', 'm1_dns_ipc_v1', 'transport', 'udp'),
                jsonb_build_object('availability', CASE WHEN has_eps THEN 'qualified' ELSE 'requires_dns_premise' END,
                    'execution_mode', 'live', 'profile', 'https-head-v1',
                    'qualification_ref', x.qualification_ref, 'reference', 'https-head-v1', 'release_sha256', x.release_sha256,
                    'schema', 'm1_https_ipc_v1', 'transport', 'tcp_tls_http11_head')
            );
        ELSE
            expected_manifests := jsonb_build_array(
                jsonb_build_object('availability', 'qualified', 'execution_mode', 'controlled_fixture', 'profile', 'dns-routing-fixture-v1',
                    'reference', 'dns_udp', 'schema', 'm1_dns_ipc_v1', 'transport', 'udp'),
                jsonb_build_object('availability', CASE WHEN has_eps THEN 'qualified' ELSE 'requires_dns_premise' END,
                    'execution_mode', 'controlled_fixture', 'profile', 'https-head-fixture-v1',
                    'reference', 'https-head-v1', 'schema', 'm1_https_head_request_v1', 'transport', 'tcp_tls_http11_head')
            );
        END IF;
        IF p->>'version' IS DISTINCT FROM 'm1_https_loop_v1'
           OR p->>'inference_profile' IS DISTINCT FROM permission->>'profile'
           OR cfg->>'timing_profile' IS DISTINCT FROM expected_timing
           OR (p->>'run_profile', p->>'execution_mode') IS DISTINCT FROM (x.request->>'run_profile', x.request->>'execution_mode')
           OR (cfg->>'run_profile', cfg->>'execution_mode') IS DISTINCT FROM (p->>'run_profile', p->>'execution_mode')
           OR (cfg->>'profile', cfg->>'recipient') IS DISTINCT FROM (permission->>'profile', permission->>'recipient')
           OR (p->>'engagement_id', p->>'campaign_id', p->>'decision_id') IS DISTINCT FROM (e::text, c::text, d::text)
           OR (x.request->>'execution_mode' = 'live' AND (p->'live_binding' IS DISTINCT FROM permission->'live_binding'
               OR p->>'qualification_purpose' IS DISTINCT FROM CASE x.request->>'run_profile'
                   WHEN 'autonomous-https-genai-live-v1' THEN 'LIVE'
                   ELSE 'HTTPS_LOOP_LAB' END))
           OR p->'manifests' IS DISTINCT FROM expected_manifests THEN
            RAISE EXCEPTION 'run_pack_binding_refused';
        END IF;
        SELECT st.step_index INTO step_idx FROM execution.https_loop_steps st WHERE st.run_id = x.run_id AND st.decision_id = d;
        IF step_idx IS NULL THEN RAISE EXCEPTION 'run_pack_binding_refused'; END IF;
        IF step_idx = 1 THEN
            IF p->'predecessor' IS DISTINCT FROM '{"availability":"absent","reason":"first_decision"}'::jsonb THEN
                RAISE EXCEPTION 'run_predecessor_refused';
            END IF;
        ELSE
            expected := execution.https_loop_step_predecessor(x.run_id, step_idx);
            prior := p->'predecessor';
            SELECT ref->>'id' INTO seed FROM jsonb_array_elements(p->'references') ref
            WHERE ref->>'owner' = 'operator' AND ref->'entity' = expected->'selected_seed_entity';
            expected := jsonb_set(expected, '{selected_seed_reference}', to_jsonb(seed));
            IF prior->>'hypothesis_summary_omission' = 'byte_bound' AND NOT prior ? 'hypothesis_summary' THEN
                expected := (expected - 'hypothesis_summary') || '{"hypothesis_summary_omission":"byte_bound"}'::jsonb;
            END IF;
            IF seed IS NULL OR prior IS DISTINCT FROM (expected - ARRAY['decision_entity','decision_event','recorded_at','selected_seed_entity'])
               OR NOT EXISTS (
                   SELECT 1 FROM jsonb_array_elements(p->'references') ref
                   WHERE ref->>'id' = 'previous_decision' AND ref->'entity' = expected->'decision_entity'
                     AND ref->'event' = expected->'decision_event' AND ref->>'status' = 'committed_historical_decision'
                     AND ref->>'source' = 'cognition' AND ref->'recorded_at' = expected->'recorded_at'
               ) THEN
                RAISE EXCEPTION 'run_predecessor_refused';
            END IF;
        END IF;
        RETURN;
    END IF;
    IF p->>'version' IS DISTINCT FROM (CASE WHEN x.request->>'version' = 'm1_autonomous_run_request_v4' THEN 'm1_context_pack_autonomous_v4' WHEN x.request->>'version' = 'm1_autonomous_run_request_v3' THEN 'm1_context_pack_autonomous_v3' WHEN x.request->>'version' = 'm1_autonomous_run_request_v2' THEN 'm1_context_pack_autonomous_v2' ELSE 'm1_context_pack_autonomous_v1' END)
       OR (x.request->>'version' IN ('m1_autonomous_run_request_v2', 'm1_autonomous_run_request_v3', 'm1_autonomous_run_request_v4') AND (p->>'inference_profile' IS DISTINCT FROM permission->>'profile' OR cfg->>'timing_profile' IS DISTINCT FROM expected_timing))
       OR (p->>'run_profile', p->>'execution_mode') IS DISTINCT FROM (x.request->>'run_profile', x.request->>'execution_mode')
       OR (cfg->>'run_profile', cfg->>'execution_mode') IS DISTINCT FROM (p->>'run_profile', p->>'execution_mode')
       OR (cfg->>'profile', cfg->>'recipient') IS DISTINCT FROM (permission->>'profile', permission->>'recipient')
       OR (p->>'engagement_id', p->>'campaign_id', p->>'decision_id') IS DISTINCT FROM (e::text, c::text, d::text)
       OR p->'manifests' IS DISTINCT FROM jsonb_build_array(CASE WHEN x.request->>'version' = 'm1_autonomous_run_request_v4'
           THEN jsonb_build_object('availability', 'qualified', 'execution_mode', 'live', 'profile', 'dns-routing-v2', 'qualification_ref', x.qualification_ref, 'reference', 'dns_udp', 'release_sha256', x.release_sha256, 'schema', 'm1_dns_ipc_v1', 'transport', 'udp')
           ELSE jsonb_build_object('availability', 'qualified', 'execution_mode', 'controlled_fixture', 'profile', 'dns-routing-fixture-v1', 'qualification_ref', x.qualification_ref, 'reference', 'dns_udp', 'release_sha256', x.release_sha256, 'schema', 'm1_dns_ipc_v1', 'transport', 'udp') END)
       OR (x.request->>'version' = 'm1_autonomous_run_request_v4' AND (p->'live_binding' IS DISTINCT FROM permission->'live_binding'
           OR p->>'qualification_purpose' IS DISTINCT FROM CASE x.request->>'run_profile' WHEN 'autonomous-dns-genai-live-v1' THEN 'LIVE' ELSE 'LAB' END)) THEN
        RAISE EXCEPTION 'run_pack_binding_refused';
    END IF;
    IF d = x.decision_one THEN
        IF p->'predecessor' IS DISTINCT FROM '{"availability":"absent","reason":"first_decision"}'::jsonb THEN
            RAISE EXCEPTION 'run_predecessor_refused';
        END IF;
    ELSE
        expected := execution.run_predecessor(x.run_id);
        prior := p->'predecessor';
        SELECT ref->>'id' INTO seed FROM jsonb_array_elements(p->'references') ref WHERE ref->>'owner' = 'operator' AND ref->'entity' = expected->'selected_seed_entity';
        expected := jsonb_set(expected, '{selected_seed_reference}', to_jsonb(seed));
        IF x.request->>'version' IN ('m1_autonomous_run_request_v2', 'm1_autonomous_run_request_v3', 'm1_autonomous_run_request_v4')
           AND prior->>'hypothesis_summary_omission' = 'byte_bound' AND NOT prior ? 'hypothesis_summary' THEN
            expected := (expected - 'hypothesis_summary') || '{"hypothesis_summary_omission":"byte_bound"}'::jsonb;
        END IF;
        IF seed IS NULL OR prior IS DISTINCT FROM (expected - ARRAY['decision_entity','decision_event','recorded_at','selected_seed_entity'])
           OR NOT EXISTS (
               SELECT 1 FROM jsonb_array_elements(p->'references') ref
               WHERE ref->>'id' = 'previous_decision' AND ref->'entity' = expected->'decision_entity'
                 AND ref->'event' = expected->'decision_event' AND ref->>'status' = 'committed_historical_decision'
                 AND ref->>'source' = 'cognition' AND ref->'recorded_at' = expected->'recorded_at'
           ) THEN
            RAISE EXCEPTION 'run_predecessor_refused';
        END IF;
    END IF;
END $$;

REVOKE ALL ON FUNCTION execution.assert_autonomous_pack(uuid, uuid, uuid, jsonb, jsonb) FROM PUBLIC;

-- 8. cognition.successor_reasoning_identity(jsonb) from actual 0038 + public HTTPS profile.
CREATE OR REPLACE FUNCTION cognition.successor_reasoning_identity(x jsonb) RETURNS boolean
LANGUAGE sql STABLE SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
    SELECT coalesce(EXISTS (
        SELECT 1 FROM execution.autonomous_runs r JOIN mission.registration_outbox m ON (m.engagement_id, m.campaign_id) = (r.e, r.c)
        JOIN execution.native_input_bindings i ON (i.e, i.c, i.d) = ((x->>'engagement')::uuid, (x->>'campaign')::uuid, (x->>'decision')::uuid)
        WHERE r.run_id = (execution.find_decision_run((x->>'engagement')::uuid, (x->>'campaign')::uuid, (x->>'decision')::uuid)).run_id
          AND i.writer_oid = r.writer_oid
          AND r.request->>'version' IN ('m1_autonomous_run_request_v2', 'm1_autonomous_run_request_v3', 'm1_autonomous_run_request_v4', 'm1_https_loop_v1')
          AND r.request->>'run_profile' IN ('autonomous-dns-fixture-v2', 'autonomous-dns-genai-live-v1', 'autonomous-dns-genai-lab-v1', 'm1_https_loop_v1', 'autonomous-https-genai-lab-v1', 'autonomous-https-genai-live-v1')
          AND (r.request->>'version' = 'm1_autonomous_run_request_v4') = (r.request->>'run_profile' IN ('autonomous-dns-genai-live-v1', 'autonomous-dns-genai-lab-v1'))
          AND (r.request->>'version' = 'm1_https_loop_v1') = (r.request->>'run_profile' IN ('m1_https_loop_v1', 'autonomous-https-genai-lab-v1', 'autonomous-https-genai-live-v1'))
          AND r.request->'live_binding' IS NOT DISTINCT FROM m.contract#>'{fields,m1_inference_permission,live_binding}'
          AND (m.contract#>>'{fields,m1_inference_permission,version}', r.request->>'version') IN
              (('m1_inference_permission_v4', 'm1_autonomous_run_request_v2'),
               ('m1_inference_permission_v5', 'm1_autonomous_run_request_v3'),
               ('m1_inference_permission_v6', 'm1_autonomous_run_request_v4'),
               ('m1_https_loop_v1', 'm1_https_loop_v1'))
          AND (m.contract#>>'{fields,m1_inference_permission,profile}') = (r.request->>'inference_profile')
          AND (m.contract#>>'{fields,m1_inference_permission,permission_id}') = (x->>'permission')
          AND r.request#>>'{context,mission,permission_id}' = x->>'permission'
          AND r.request#>>'{context,mission,exercise_mode}' = x->>'source_mode'
          AND m.contract#>>'{fields,exercise_mode}' = x->>'source_mode'
          AND r.request#>>'{context,mission,expected_mission_revision}' = x->>'mission_revision'
          AND (m.contract->>'owner_revision') = (x->>'mission_revision')
          AND (x->'version') = '2'::jsonb AND x->>'version' = '2'
          AND jsonb_typeof(x->'provenance') = 'array'
          AND NOT EXISTS (
              SELECT 1 FROM execution.inference_calls a WHERE (a.e, a.c, a.d) = (i.e, i.c, i.d)
                AND ((a.p::jsonb->>'version') IS DISTINCT FROM (CASE
                    WHEN r.request->>'version' = 'm1_https_loop_v1' THEN 'm1_https_loop_v1'
                    WHEN r.request->>'version' = 'm1_autonomous_run_request_v4' THEN 'm1_context_pack_autonomous_v4'
                    WHEN r.request->>'version' = 'm1_autonomous_run_request_v3' THEN 'm1_context_pack_autonomous_v3'
                    ELSE 'm1_context_pack_autonomous_v2' END)
                  OR (a.p::jsonb->>'inference_profile') IS DISTINCT FROM r.request->>'inference_profile')
          )
    ), false)
$$;

REVOKE ALL ON FUNCTION cognition.successor_reasoning_identity(jsonb) FROM PUBLIC;

-- 9. execution.run_current(uuid) from actual 0038 + public LIVE purpose.
CREATE OR REPLACE FUNCTION execution.run_current(r uuid) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
#variable_conflict use_variable
DECLARE
    x execution.autonomous_runs; y execution.autonomous_control;
    s jsonb; p jsonb; n bigint; is_live_qual boolean; exp_purpose text;
BEGIN
    SELECT * INTO x FROM execution.autonomous_runs WHERE run_id = r;
    SELECT * INTO y FROM execution.autonomous_control WHERE run_id = r;
    n := floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint;
    IF x.writer_oid IS DISTINCT FROM (SELECT oid FROM pg_catalog.pg_roles WHERE rolname = session_user)
       OR NOT pg_has_role(session_user, 'dw_m1_broker', 'MEMBER') OR y.status IS DISTINCT FROM 'running'
       OR n >= least(x.deadline_at_ms, y.lease_until_ms) THEN
        RAISE EXCEPTION 'run_not_current';
    END IF;
    s := mission.current_inference_publication(x.e, x.c, x.decision_one); p := s->'fields'->'m1_inference_permission';
    is_live_qual := x.request->>'version' = 'm1_autonomous_run_request_v4'
        OR (x.request->>'version' = 'm1_https_loop_v1' AND x.request->>'execution_mode' = 'live');
    exp_purpose := CASE x.request->>'run_profile'
        WHEN 'autonomous-dns-genai-live-v1' THEN 'LIVE'
        WHEN 'autonomous-https-genai-live-v1' THEN 'LIVE'
        WHEN 'autonomous-https-genai-lab-v1' THEN 'HTTPS_LOOP_LAB'
        ELSE 'LAB' END;
    IF s IS NULL OR NOT execution.inference_profile_matches(p)
       OR (p->>'version', p->>'run_profile', p->>'execution_mode') IS DISTINCT FROM (
           CASE WHEN x.request->>'version' = 'm1_https_loop_v1' THEN 'm1_https_loop_v1'
                WHEN x.request->>'version' = 'm1_autonomous_run_request_v4' THEN 'm1_inference_permission_v6'
                WHEN x.request->>'version' = 'm1_autonomous_run_request_v3' THEN 'm1_inference_permission_v5'
                WHEN x.request->>'version' = 'm1_autonomous_run_request_v2' THEN 'm1_inference_permission_v4'
                ELSE 'm1_inference_permission_v3' END,
           x.request->>'run_profile', x.request->>'execution_mode')
       OR (x.request->>'version' IN ('m1_autonomous_run_request_v2','m1_autonomous_run_request_v3','m1_autonomous_run_request_v4','m1_https_loop_v1') AND x.request->>'inference_profile' IS DISTINCT FROM p->>'profile')
       OR p->>'permission_id' IS DISTINCT FROM x.request#>>'{context,mission,permission_id}'
       OR (is_live_qual AND (
           x.request->'live_binding' IS DISTINCT FROM p->'live_binding'
           OR NOT EXISTS (SELECT 1 FROM execution.live_qualifications z WHERE z.qualification_ref = x.qualification_ref
               AND n >= z.valid_from_ms AND n < z.valid_until_ms AND z.release_sha256 = x.release_sha256
               AND z.run_profile = x.request->>'run_profile' AND host(z.resolver_ipv4) = x.request#>>'{live_binding,resolver_ipv4}'
               AND z.purpose = exp_purpose)))
       OR p->'provider_terms_approved' IS DISTINCT FROM 'true'::jsonb
       OR (p->>'provider_terms_ref')::uuid IS NULL OR (p->>'provider_terms_ref')::uuid = '00000000-0000-0000-0000-000000000000'::uuid
       OR jsonb_typeof(p->'field_classes') IS DISTINCT FROM 'array' OR jsonb_array_length(p->'field_classes') <> 9
       OR NOT p->'field_classes' ?& ARRAY['mission_question_constraints','scoped_opaque_references','owner_qualified_summaries','admitted_operator_premises','manifest_availability','omissions_unknown','capacity','admitted_repair_fields_codes','admitted_campaign_decision_feedback']
       OR (p->'engagement_id',p->'campaign_id',p->'operator_ref',p->'authority_ref',p->'authority_revision',p->'goal_ref',p->'exercise_mode',p->'mission_revision') IS DISTINCT FROM
          (s->'engagement_id',s->'campaign_id',s->'fields'->'operator_ref',s->'fields'->'authority_ref',s->'fields'->'authority_revision',s->'fields'->'goal_ref',s->'fields'->'exercise_mode','1'::jsonb)
       OR n >= (p->>'ends_at')::bigint * 1000 OR n < (p->>'starts_at')::bigint * 1000
       OR n >= (s->'fields'->>'ends_at')::bigint * 1000 OR n < (s->'fields'->>'starts_at')::bigint * 1000
       OR NOT EXISTS (SELECT 1 FROM trajectory.registration_history h WHERE (h.engagement_id,h.campaign_id,h.operation_id,h.event_id,h.status,h.contract) = (x.e,x.c,(s->>'operation_id')::uuid,(s->>'event_id')::uuid,'accepted',s))
       OR EXISTS (SELECT 1 FROM trajectory.registration_history h WHERE (h.engagement_id,h.campaign_id) = (x.e,x.c) AND h.status = 'anomaly') THEN
        RAISE EXCEPTION 'run_authority_unavailable';
    END IF;
    IF p->>'version' IN ('m1_inference_permission_v4','m1_inference_permission_v5','m1_inference_permission_v6','m1_https_loop_v1') AND EXISTS (
        SELECT 1 FROM execution.autonomous_phases a WHERE a.run_id = r AND a.phase = y.phase AND a.status = 'started'
        AND n >= a.recorded_at_ms + CASE
            WHEN a.phase IN ('acquisition','acquisition_one','acquisition_two','acquisition_three') THEN 60000
            WHEN x.request->>'version' IN ('m1_autonomous_run_request_v3','m1_autonomous_run_request_v4','m1_https_loop_v1')
                 AND x.request->>'inference_profile' IN ('deepseek-genai-v4-pro-low-v2','fixture-genai-v4-pro-low-v2') THEN 254000
            ELSE 134000 END
    ) THEN
        RAISE EXCEPTION 'run_phase_expired';
    END IF;
    RETURN s;
END $$;

REVOKE ALL ON FUNCTION execution.run_current(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION execution.run_current(uuid) TO dw_m1_broker;

-- 10. execution.run_summary_without_diagnostics(uuid) from actual 0038 + public LIVE purpose.
CREATE OR REPLACE FUNCTION execution.run_summary_without_diagnostics(r uuid) RETURNS jsonb
LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, pg_temp AS $$
DECLARE
    x execution.autonomous_runs; y execution.autonomous_control; status text; summary jsonb;
    n bigint := floor(extract(epoch FROM clock_timestamp()) * 1000)::bigint;
    exp_purpose text; qual_ok boolean;
BEGIN
    IF execution.run_record(r) IS NULL THEN RAISE EXCEPTION 'run_identity_unavailable'; END IF;
    SELECT * INTO x FROM execution.autonomous_runs WHERE run_id = r;
    SELECT * INTO y FROM execution.autonomous_control WHERE run_id = r;
    status := CASE WHEN y.status = 'running' AND least(y.lease_until_ms, x.deadline_at_ms) <= n THEN 'unknown_supervisor_lost' ELSE y.status END;
    exp_purpose := CASE x.request->>'run_profile'
        WHEN 'autonomous-dns-genai-live-v1' THEN 'LIVE'
        WHEN 'autonomous-https-genai-live-v1' THEN 'LIVE'
        WHEN 'autonomous-https-genai-lab-v1' THEN 'HTTPS_LOOP_LAB'
        ELSE 'LAB' END;
    qual_ok := x.request->>'execution_mode' = 'live' AND coalesce((
        SELECT n >= z.valid_from_ms AND n < z.valid_until_ms AND z.run_profile = x.request->>'run_profile'
           AND z.release_sha256 = x.release_sha256 AND host(z.resolver_ipv4) = x.request#>>'{live_binding,resolver_ipv4}'
           AND z.purpose = exp_purpose
        FROM execution.live_qualifications z WHERE z.qualification_ref = x.qualification_ref
    ), false);
    IF x.request->>'version' = 'm1_https_loop_v1' THEN
        summary := jsonb_build_object(
            'kind', 'm1_https_loop_run_receipt_v1', 'run_id', r, 'run_profile', x.request->'run_profile',
            'execution_mode', x.request->'execution_mode', 'inference_profile', x.request->'inference_profile',
            'status', status, 'phase', y.phase, 'dispatch_granted', false,
            'phases', (SELECT coalesce(jsonb_agg(jsonb_build_object('phase', p.phase, 'status', p.status, 'recorded_at_ms', p.recorded_at_ms) ORDER BY p.recorded_at_ms), '[]') FROM execution.autonomous_phases p WHERE p.run_id = r),
            'steps', execution.https_loop_steps_for_run(r),
            'inference', (SELECT coalesce(jsonb_agg(jsonb_build_object('decision', ic.d, 'call', ic.call, 'binding', ic.binding, 'state', ic.state, 'reported', ic.usage) ORDER BY ic.d, ic.call), '[]')
                FROM execution.inference_calls ic JOIN execution.https_loop_steps st ON st.run_id = r AND st.decision_id = ic.d WHERE (ic.e, ic.c) = (x.e, x.c)),
            'dns_effect_count', (SELECT count(*) FROM execution.fixture_dns_results WHERE run_id = r)
                + (SELECT count(*) FROM execution.live_dns_results WHERE run_id = r),
            'head_effect_count', (SELECT count(*) FROM execution.fixture_https_results WHERE run_id = r)
                + (SELECT count(*) FROM execution.live_https_results WHERE run_id = r),
            'decision_count', (SELECT count(*) FROM cognition.reasoning_decisions cd JOIN execution.https_loop_steps st ON st.run_id = r AND st.decision_id = cd.d WHERE (cd.e, cd.c) = (x.e, x.c)),
            'decision_history_count', (SELECT count(*) FROM trajectory.reasoning_history h JOIN execution.https_loop_steps st ON st.run_id = r AND st.decision_id = h.operation_id WHERE (h.engagement_id, h.campaign_id) = (x.e, x.c) AND h.status = 'accepted'),
            'terrain_history_count', (SELECT count(*) FROM trajectory.terrain_history th JOIN execution.https_loop_steps st ON st.run_id = r AND th.operation_id IN (st.terrain_operation_id, st.head_terrain_operation_id) WHERE th.status = 'accepted'),
            'recorded_decisions', (SELECT coalesce(jsonb_agg(jsonb_build_object('step_index', st.step_index, 'decision', cd.d, 'event', cd.event,
                'version', cd.payload->'version', 'disposition', cd.payload->'disposition', 'proposal', cd.payload->'proposal',
                'occurred_at_ms', cd.payload->'occurred_at_ms', 'recorded_at_ms', cd.payload->'recorded_at_ms', 'dispatch_granted', false,
                'history', CASE WHEN EXISTS (SELECT 1 FROM trajectory.reasoning_history h WHERE (h.engagement_id, h.campaign_id, h.operation_id, h.event_id, h.status, h.contract) = (cd.e, cd.c, cd.d, cd.event, 'accepted', cd.payload)) THEN 'completed' ELSE 'pending_unknown' END)
                ORDER BY st.step_index), '[]')
                FROM execution.https_loop_steps st JOIN cognition.reasoning_decisions cd ON (cd.e, cd.c, cd.d) = (x.e, x.c, st.decision_id) WHERE st.run_id = r),
            'https_results', (SELECT coalesce(jsonb_agg(res_row ORDER BY (res_row->>'step_index')::int), '[]') FROM (
                SELECT jsonb_build_object('step_index', fr.step_index, 'attempt', fr.attempt, 'result', fr.result,
                    'endpoint_ref', fr.result_payload->'endpoint_ref', 'outcome', fr.result_payload->'outcome', 'status_code', fr.result_payload->'status_code',
                    'whole_host_proven', false, 'objective_completed', false) AS res_row
                FROM execution.fixture_https_results fr WHERE fr.run_id = r
                UNION ALL
                SELECT jsonb_build_object('step_index', lr.step_index, 'attempt', lr.attempt, 'result', lr.result,
                    'endpoint_ref', lr.result_payload->'endpoint_ref', 'outcome', lr.result_payload->'outcome', 'status_code', lr.result_payload->'status_code',
                    'whole_host_proven', false, 'objective_completed', false) AS res_row
                FROM execution.live_https_results lr WHERE lr.run_id = r
            ) combined)
        );
        IF x.request->>'execution_mode' = 'live' THEN
            summary := summary || jsonb_build_object('live_qualified', qual_ok);
        END IF;
        RETURN summary;
    END IF;
    summary := jsonb_build_object(
        'kind', 'm1_autonomous_run_receipt_v1', 'run_id', r, 'run_profile', x.request->'run_profile',
        'execution_mode', x.request->'execution_mode', 'status', status, 'phase', y.phase, 'dispatch_granted', false,
        'live_qualified', qual_ok,
        'decision_one', x.decision_one, 'decision_two', x.decision_two, 'attempt', x.attempt, 'result', x.result, 'terrain_operation', x.terrain_operation,
        'phases', (SELECT coalesce(jsonb_agg(jsonb_build_object('phase', p.phase, 'status', p.status, 'recorded_at_ms', p.recorded_at_ms) ORDER BY p.recorded_at_ms), '[]') FROM execution.autonomous_phases p WHERE run_id = r),
        'inference', (SELECT coalesce(jsonb_agg(jsonb_build_object('decision', ic.d, 'call', ic.call, 'binding', ic.binding, 'state', ic.state, 'reported', ic.usage) ORDER BY ic.d, ic.call), '[]') FROM execution.inference_calls ic WHERE (ic.e, ic.c) = (x.e, x.c) AND ic.d IN (x.decision_one, x.decision_two)),
        'acquisition', CASE WHEN x.request->>'version' = 'm1_autonomous_run_request_v4' THEN CASE WHEN EXISTS (SELECT 1 FROM execution.live_dns_results WHERE run_id = r) THEN 'committed_live_result' WHEN EXISTS (SELECT 1 FROM execution.live_effect_sessions WHERE run_id = r) THEN 'reserved_outcome_unknown' ELSE 'not_reserved' END
            WHEN EXISTS (SELECT 1 FROM execution.fixture_dns_results WHERE run_id = r) THEN 'committed_fixture_result' WHEN EXISTS (SELECT 1 FROM execution.fixture_dns_attempts WHERE run_id = r) THEN 'reserved_outcome_unknown' ELSE 'not_reserved' END,
        'terrain', CASE WHEN EXISTS (SELECT 1 FROM terrain.outbox WHERE operation_id = x.terrain_operation) THEN 'committed' ELSE 'pending_or_not_requested' END,
        'effect_count', (SELECT count(*) FROM execution.fixture_dns_results WHERE run_id = r) + (SELECT count(*) FROM execution.live_dns_results WHERE run_id = r),
        'decision_count', (SELECT count(*) FROM cognition.reasoning_decisions cd WHERE (cd.e, cd.c) = (x.e, x.c) AND cd.d IN (x.decision_one, x.decision_two)),
        'decision_history_count', (SELECT count(*) FROM trajectory.reasoning_history h WHERE (h.engagement_id, h.campaign_id) = (x.e, x.c) AND h.operation_id IN (x.decision_one, x.decision_two) AND h.status = 'accepted'),
        'terrain_history_count', (SELECT count(*) FROM trajectory.terrain_history h WHERE h.operation_id = x.terrain_operation AND h.status = 'accepted')
    );
    IF x.request->>'version' IN ('m1_autonomous_run_request_v2', 'm1_autonomous_run_request_v3', 'm1_autonomous_run_request_v4') THEN
        summary := summary || jsonb_build_object('inference_profile', x.request->'inference_profile',
            'recorded_decisions', (SELECT coalesce(jsonb_agg(jsonb_build_object('decision', cd.d, 'event', cd.event,
                'version', cd.payload->'version', 'disposition', cd.payload->'disposition', 'proposal', cd.payload->'proposal',
                'occurred_at_ms', cd.payload->'occurred_at_ms', 'recorded_at_ms', cd.payload->'recorded_at_ms', 'dispatch_granted', false,
                'current_use', CASE WHEN cd.payload->>'disposition' = 'recorded_stale_premises' THEN 'blocked_stale_premises' WHEN cd.payload->>'disposition' = 'validated_proposal' THEN 'requires_current_owner_admission' ELSE 'not_admitted' END,
                'history', CASE WHEN EXISTS (SELECT 1 FROM trajectory.reasoning_history h WHERE (h.engagement_id, h.campaign_id, h.operation_id, h.event_id, h.status, h.contract) = (cd.e, cd.c, cd.d, cd.event, 'accepted', cd.payload)) THEN 'completed' ELSE 'pending_unknown' END)
                ORDER BY CASE WHEN cd.d = x.decision_one THEN 0 ELSE 1 END), '[]') FROM cognition.reasoning_decisions cd WHERE (cd.e, cd.c) = (x.e, x.c) AND cd.d IN (x.decision_one, x.decision_two)));
    END IF;
    RETURN summary;
END $$;

REVOKE ALL ON FUNCTION execution.run_summary_without_diagnostics(uuid) FROM PUBLIC;
GRANT EXECUTE ON FUNCTION execution.run_summary_without_diagnostics(uuid) TO dw_m1_broker;

COMMIT;
