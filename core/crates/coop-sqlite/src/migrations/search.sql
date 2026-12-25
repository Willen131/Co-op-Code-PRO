CREATE VIRTUAL TABLE IF NOT EXISTS orchestration_v2_message_search USING fts5( text, content = '', contentless_delete = 1, tokenize = 'trigram remove_diacritics 1' );
