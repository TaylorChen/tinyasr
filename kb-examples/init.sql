CREATE VIRTUAL TABLE docs USING fts5(content, tokenize='trigram');
INSERT INTO docs(content) VALUES ('语音转写');
