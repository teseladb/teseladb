select * from searched where body @@@ 'text 7'
%%
select id from searched where body @@@ 'text 7' order by tesela_score(searched) desc limit 3
%%
select id from searched where body @@@ 'text 7' order by tesela_score(searched) limit 3
%%
select id from searched order by tesela_score(searched) desc limit 3
%%
select id from searched_few where body @@@ 'text 7'
